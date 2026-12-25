pub mod db_config;
pub mod pcan;
pub mod recorder;

pub use db_config::{
    build_pg_config, build_rustls_connector, default_legacy_env_paths, is_local_host,
    load_or_migrate_db_config, load_persisted_db_config, resolve_db_config_path,
    save_persisted_db_config, scrub_pg_keys_from_env_file, should_use_tls, validate_db_config,
    CredentialStore, DbConfig, DbConfigPublic, DbTlsMode, LegacyDbConfigInput,
    MemoryCredentialStore, OsKeyringStore, PersistedDbConfig, SaveDbConfigInput,
};
use pcan::{is_status_hardware_ok, PcanDriver, PCAN_BAUD_500K};
use recorder::{
    load_ride_from_path, pick_folder_native, resolve_default_save_dir, RecorderState,
    RecordingStatus, RideData, RideSummary,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tokio_postgres::NoTls;

// ── Data models ──

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct EngineData {
    pub voltage1: f64,
    pub voltage2: f64,
    pub voltage3: f64,
    pub current1: f64,
    pub current2: f64,
    pub current3: f64,
    pub power1: f64,
    pub power2: f64,
    pub power3: f64,
    pub temperature: f64,
    pub rpm: f64,
}

/// Single timestamped flowmeter sample decoded from FCCU_HYDROGEN (0x502)
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct FlowSample {
    pub t_ms: u64,
    pub flow: f64,
}

/// CAN data received from the bus — maps to DBC signals
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct CanReadData {
    // MCU_ANALOG_FUEL_CELL (0x104)
    pub fc_output_voltage: f64,
    pub fc_output_current: f64,
    pub h2_high_pressure: f64,
    pub h2_leakage_sensor_voltage: f64,
    // MCU_ANALOG_POWERTRAIN (0x105)
    pub sc_voltage: f64,
    pub sc_current: f64,
    pub mc_supply_voltage: f64,
    pub mc_supply_current: f64,
    // MCU_ANALOG_ACCESSORY (0x106)
    pub ab_voltage: f64,
    pub ab_current: f64,
    // MCU_ANALOG_DRIVE (0x107)
    pub rpm: f64,
    pub speed: f64,
    // MCU_ANALOG_PEDALS (0x103) & MCU_ANALOG_OUTPUTS (0x109)
    pub accel_pedal_voltage: f64,
    pub brake_pedal_voltage: f64,
    pub accel_output_voltage: f64,
    pub brake_output_voltage: f64,
    // FCCU_POWER (0x503)
    pub fccu_fc_voltage: f64,
    pub fccu_fc_current: f64,
    pub fccu_dcdc_voltage: f64,
    pub fccu_dcdc_current: f64,
    // FCCU_ENVIRONMENT (0x504)
    pub fc_temp: f64,
    pub ambient_temp: f64,
    pub ambient_humidity: f64,
    pub ambient_pressure: f64,
    // FCCU_STATE (0x500)
    pub fccu_state: u8,
    pub fccu_main_valve: bool,
    pub fccu_purge_valve: bool,
    pub fccu_fan_state: bool,
    pub fccu_fan_duty: u8,
    // FCCU_VERSION (0x501)
    pub fccu_version: String,
    pub fccu_build_id: u32,
    pub fccu_vehicle_type: u8,
    pub fccu_fuelcell_type: u8,
    // FCCU_HYDROGEN (0x502) & FCCU_HYDROGEN_TOTAL (0x506)
    pub h2_flow: f64,
    #[serde(default)]
    pub h2_flow_samples: Vec<FlowSample>,
    pub h2_lp_pressure: f64,
    pub h2_hp_pressure: f64,
    pub fccu_leakage_voltage: f64,
    pub h2_total_volume: f64,
    // FCCU_CURRENTS (0x505)
    pub fccu_load_current: f64,
    pub fccu_ho_current_1: f64,
    pub fccu_ho_current_2: f64,
    pub fccu_ho_current_3: f64,
    // PROTIUM_POWER (0x200)
    pub fc_w: f64,
    pub energy_wh: f64,
    // MCU_STATE (0x100) & MCU_FAULTS (0x101)
    pub mcu_status: u8,
    pub vehicle_type: u8,
    pub vehicle_allowed_to_move: bool,
    pub motor_controller_enabled: bool,
    pub main_valve_enabled: bool,
    pub mcu_active_faults: Vec<String>,
    // CCU_STATUS (0x10F)
    pub ccu_status: u8,
    // SWU_STATUS (0x300)
    pub swu_can_state: u8,
    pub lap_number: u8,
    pub lap_time_ms: u32,
    pub total_time_ms: u32,
    // LCU_STATUS (0x401)
    pub lcu_front_fault: bool,
    pub lcu_back_fault: bool,
}

// ── Shared PCAN state ──

pub type PcanHolder = Arc<RwLock<Option<Arc<PcanDriver>>>>;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CanConnectionInfo {
    pub connected: bool,
    pub channel: Option<u16>,
    pub channel_label: String,
    pub baudrate_label: String,
    pub manual_disconnected: bool,
}

impl Default for CanConnectionInfo {
    fn default() -> Self {
        Self {
            connected: false,
            channel: None,
            channel_label: "Rozłączono".to_string(),
            baudrate_label: "500 kbit/s".to_string(),
            manual_disconnected: false,
        }
    }
}

pub fn format_pcan_channel_label(channel: u16) -> String {
    if (0x51..=0x58).contains(&channel) {
        format!("PCAN_USBBUS{} (0x{:02X})", channel - 0x50, channel)
    } else {
        format!("0x{:02X}", channel)
    }
}

pub const SYSTEM_ENABLE_CYCLE_MS: u64 = 100;

pub struct CanState {
    pub holder: PcanHolder,
    pub manual_disconnected: Arc<AtomicBool>,
    pub system_enable_cyclic: Arc<AtomicBool>,
}

impl CanState {
    pub fn new(holder: PcanHolder, manual_disconnected: Arc<AtomicBool>) -> Self {
        Self {
            holder,
            manual_disconnected,
            system_enable_cyclic: Arc::new(AtomicBool::new(false)),
        }
    }

    fn driver(&self) -> Option<Arc<PcanDriver>> {
        self.holder.read().ok().and_then(|guard| guard.clone())
    }
}

fn set_driver(holder: &PcanHolder, driver: Option<Arc<PcanDriver>>) {
    if let Ok(mut guard) = holder.write() {
        *guard = driver;
    }
}

pub fn read_can_connection_info(can_state: &CanState) -> CanConnectionInfo {
    let manual = can_state.manual_disconnected.load(Ordering::SeqCst);
    if let Some(driver) = can_state.driver() {
        if driver.is_hardware_ok() {
            let ch = driver.channel();
            return CanConnectionInfo {
                connected: true,
                channel: Some(ch),
                channel_label: format_pcan_channel_label(ch),
                baudrate_label: "500 kbit/s".to_string(),
                manual_disconnected: false,
            };
        }
    }
    CanConnectionInfo {
        connected: false,
        channel: None,
        channel_label: if manual {
            "Rozłączono ręcznie".to_string()
        } else {
            "Rozłączono".to_string()
        },
        baudrate_label: "500 kbit/s".to_string(),
        manual_disconnected: manual,
    }
}

fn emit_can_connection_info<R: Runtime>(app_handle: &AppHandle<R>, info: &CanConnectionInfo) {
    let _ = app_handle.emit("can-connection-status", info.connected);
    let _ = app_handle.emit("can-connection-info", info.clone());
}

// ── PostgreSQL configuration & state ──

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DbStatus {
    pub connected: bool,
    pub message: String,
}

pub struct DbConfigState {
    pub tx: tokio::sync::watch::Sender<DbConfig>,
    pub status: Arc<RwLock<DbStatus>>,
    pub manual_disconnected: Arc<AtomicBool>,
    pub config_path: PathBuf,
    pub cred_store: Arc<dyn CredentialStore>,
}

// ── PostgreSQL stream (Grafana tab) ──

fn update_db_status(
    app_handle: &AppHandle,
    status_arc: &Arc<RwLock<DbStatus>>,
    connected: bool,
    message: String,
) {
    let status = DbStatus { connected, message };
    if let Ok(mut s) = status_arc.write() {
        *s = status.clone();
    }
    let _ = app_handle.emit("db-connection-status", status);
}

fn format_pg_error(e: &tokio_postgres::Error) -> String {
    if let Some(db_err) = e.as_db_error() {
        return match db_err.detail() {
            Some(detail) => format!("{} ({})", db_err.message(), detail),
            None => db_err.message().to_string(),
        };
    }
    if let Some(source) = std::error::Error::source(e) {
        return format!("{}: {}", e, source);
    }
    e.to_string()
}

fn start_pg_stream(
    app_handle: AppHandle,
    mut config_rx: tokio::sync::watch::Receiver<DbConfig>,
    status_arc: Arc<RwLock<DbStatus>>,
    manual_disconnected: Arc<AtomicBool>,
    recorder: RecorderState,
) {
    tauri::async_runtime::spawn(async move {
        loop {
            if manual_disconnected.load(Ordering::SeqCst) {
                update_db_status(
                    &app_handle,
                    &status_arc,
                    false,
                    "Rozłączono ręcznie".to_string(),
                );
                let _ = config_rx.changed().await;
                continue;
            }

            let current_config = config_rx.borrow_and_update().clone();
            let use_tls = should_use_tls(&current_config);
            let pg_config = build_pg_config(&current_config);

            update_db_status(
                &app_handle,
                &status_arc,
                false,
                format!(
                    "Łączenie z {}:{}{}...",
                    current_config.host,
                    current_config.port,
                    if use_tls { " (TLS)" } else { "" }
                ),
            );

            println!(
                "Łączenie z PostgreSQL: host={} port={} user={} dbname={} tls={}",
                current_config.host,
                current_config.port,
                current_config.user,
                current_config.dbname,
                use_tls
            );

            let connect_result = if use_tls {
                match build_rustls_connector() {
                    Ok(tls) => {
                        tokio::select! {
                            res = pg_config.connect(tls) => Some(res.map(|(c, conn)| {
                                tokio::spawn(async move {
                                    if let Err(e) = conn.await {
                                        eprintln!("PostgreSQL TLS connection error: {:?}", e);
                                    }
                                });
                                c
                            })),
                            _ = config_rx.changed() => None,
                        }
                    }
                    Err(tls_err) => {
                        eprintln!("Błąd konfiguracji TLS dla PostgreSQL: {}", tls_err);
                        update_db_status(
                            &app_handle,
                            &status_arc,
                            false,
                            format!("Błąd TLS: {}", tls_err),
                        );
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                            _ = config_rx.changed() => {}
                        }
                        continue;
                    }
                }
            } else {
                tokio::select! {
                    res = pg_config.connect(NoTls) => Some(res.map(|(c, conn)| {
                        tokio::spawn(async move {
                            if let Err(e) = conn.await {
                                eprintln!("PostgreSQL connection error: {:?}", e);
                            }
                        });
                        c
                    })),
                    _ = config_rx.changed() => None,
                }
            };

            let client = match connect_result {
                Some(Ok(client)) => {
                    println!(
                        "Połączono z PostgreSQL/TimescaleDB{}!",
                        if use_tls { " (TLS)" } else { "" }
                    );
                    update_db_status(
                        &app_handle,
                        &status_arc,
                        true,
                        format!(
                            "Połączono ({}{} @ {}:{})",
                            if use_tls { "TLS: " } else { "" },
                            current_config.dbname,
                            current_config.host,
                            current_config.port
                        ),
                    );
                    client
                }
                Some(Err(e)) => {
                    let details = format_pg_error(&e);
                    eprintln!("Błąd połączenia z PostgreSQL: {}. Ponowna próba za 3s...", details);
                    update_db_status(
                        &app_handle,
                        &status_arc,
                        false,
                        format!("Błąd połączenia: {}", details),
                    );

                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                        _ = config_rx.changed() => {}
                    }
                    continue;
                }
                None => continue,
            };

            let mut is_connected = true;
            while is_connected {
                tokio::select! {
                    _ = config_rx.changed() => {
                        println!("Wykryto zmianę konfiguracji bazy danych, zamykanie obecnego połączenia...");
                        is_connected = false;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        let result = client
                            .query_opt(
                                "SELECT voltage1, voltage2, voltage3, current1, current2, current3, \
                                        power1, power2, power3, temperature, rpm \
                                 FROM sensor_readings \
                                 ORDER BY time DESC \
                                 LIMIT 1",
                                &[],
                            )
                            .await;

                        match result {
                            Ok(Some(row)) => {
                                let get_f64 = |col: &str| row.get::<_, Option<f64>>(col).unwrap_or(0.0);
                                let data = EngineData {
                                    voltage1: get_f64("voltage1"),
                                    voltage2: get_f64("voltage2"),
                                    voltage3: get_f64("voltage3"),
                                    current1: get_f64("current1"),
                                    current2: get_f64("current2"),
                                    current3: get_f64("current3"),
                                    power1: get_f64("power1"),
                                    power2: get_f64("power2"),
                                    power3: get_f64("power3"),
                                    temperature: get_f64("temperature"),
                                    rpm: get_f64("rpm"),
                                };

                                recorder.record_grafana_sample(&data);
                                let _ = app_handle.emit("engine-data-update", data);
                            }
                            Ok(None) => {}
                            Err(e) => {
                                let details = format_pg_error(&e);
                                eprintln!("PostgreSQL query error: {}", details);
                                update_db_status(
                                    &app_handle,
                                    &status_arc,
                                    false,
                                    format!("Błąd zapytania: {}", details),
                                );
                                is_connected = false;
                            }
                        }
                    }
                }
            }
        }
    });
}

// ── CAN frame decoder with DBC parser ──

/// Load or parse the vehicle DBC definition using can_decode::Parser.
pub fn create_dbc_parser() -> can_decode::Parser {
    let mut parser = can_decode::Parser::new();
    let loaded = if let Ok(path) = std::env::var("DBC_FILE_PATH") {
        parser.add_from_dbc_file(std::path::Path::new(&path)).is_ok()
    } else {
        ["can/vehicle.dbc", "src-tauri/can/vehicle.dbc"]
            .map(std::path::Path::new)
            .into_iter()
            .find(|p| p.exists())
            .is_some_and(|p| parser.add_from_dbc_file(p).is_ok())
    };

    if !loaded {
        const EMBEDDED_DBC: &str = include_str!("../can/vehicle.dbc");
        if let Err(e) = parser.add_from_str(EMBEDDED_DBC) {
            eprintln!("[DBC] Błąd ładowania wbudowanego pliku DBC: {:?}", e);
        } else {
            println!(
                "[DBC] Załadowano wbudowany plik DBC ({} definicji wiadomości)",
                parser.msg_defs().len()
            );
        }
    } else {
        println!(
            "[DBC] Załadowano plik DBC z dysku ({} definicji wiadomości)",
            parser.msg_defs().len()
        );
    }

    parser
}

/// Decode a single CAN frame into the aggregated CanReadData struct using DBC definitions.
/// Automatically handles bit unpacking, byte order, signed values, scaling factors, and offsets.
pub fn decode_can_frame(
    parser: &can_decode::Parser,
    data: &mut CanReadData,
    id: u32,
    payload: &[u8],
) {
    let mut buf = [0u8; 8];
    let len = payload.len().min(8);
    buf[..len].copy_from_slice(&payload[..len]);

    // Check with standard ID, or extended ID (bit 31 set as per DBC extended ID convention)
    let Some(msg) = parser
        .decode_msg(id, &buf)
        .or_else(|| parser.decode_msg(id | (1 << 31), &buf))
    else {
        return;
    };

    macro_rules! set_phys {
        ($sig:expr, $target:expr) => {
            if let Some(s) = msg.signals.get($sig) {
                $target = s.value.physical;
            }
        };
    }
    macro_rules! set_bool {
        ($sig:expr, $target:expr) => {
            if let Some(s) = msg.signals.get($sig) {
                $target = s.value.physical > 0.0;
            }
        };
    }
    macro_rules! set_u8 {
        ($sig:expr, $target:expr) => {
            if let Some(s) = msg.signals.get($sig) {
                $target = s.value.raw.unwrap_or(s.value.physical as i128) as u8;
            }
        };
    }
    macro_rules! set_u32 {
        ($sig:expr, $target:expr) => {
            if let Some(s) = msg.signals.get($sig) {
                $target = s.value.raw.unwrap_or(s.value.physical as i128) as u32;
            }
        };
    }

    match msg.name.as_str() {
        "CCU_STATUS" => {
            set_u8!("STATUS", data.ccu_status);
        }
        "MCU_STATE" => {
            set_u8!("STATUS", data.mcu_status);
            set_u8!("VEHICLE_TYPE", data.vehicle_type);
            set_bool!("VEHICLE_ALLOWED_TO_MOVE", data.vehicle_allowed_to_move);
            set_bool!("MOTOR_CONTROLLER_ENABLED", data.motor_controller_enabled);
            set_bool!("MAIN_VALVE_ENABLED", data.main_valve_enabled);
        }
        "MCU_FAULTS" => {
            const FAULT_SIGNALS: &[&str] = &[
                "EMERGENCY_SWITCH",
                "EMERGENCY_DEAD_MANS_SWITCH",
                "EMERGENCY_LEAKAGE_DETECTED",
                "ERROR_FC_V_LOW",
                "ERROR_FC_V_HIGH",
                "ERROR_FC_C_LOW",
                "ERROR_FC_C_HIGH",
                "ERROR_SC_V_LOW",
                "ERROR_SC_V_HIGH",
                "ERROR_SC_C_LOW",
                "ERROR_SC_C_HIGH",
                "ERROR_MC_V_LOW",
                "ERROR_MC_V_HIGH",
                "ERROR_MC_C_LOW",
                "ERROR_MC_C_HIGH",
                "ERROR_AB_V_LOW",
                "ERROR_AB_V_HIGH",
                "ERROR_AB_C_LOW",
                "ERROR_AB_C_HIGH",
            ];
            data.mcu_active_faults = FAULT_SIGNALS
                .iter()
                .filter(|&&sig| {
                    msg.signals
                        .get(sig)
                        .is_some_and(|s| s.value.physical > 0.0)
                })
                .map(|&sig| sig.to_string())
                .collect();
        }
        "MCU_ANALOG_PEDALS" => {
            set_phys!("ACCELERATION_PEDAL_VOLTAGE", data.accel_pedal_voltage);
            set_phys!("BRAKE_PEDAL_VOLTAGE", data.brake_pedal_voltage);
        }
        "MCU_ANALOG_OUTPUTS" => {
            set_phys!("ACCELERATION_OUTPUT_VOLTAGE", data.accel_output_voltage);
            set_phys!("BRAKE_OUTPUT_VOLTAGE", data.brake_output_voltage);
        }
        "MCU_ANALOG_FUEL_CELL" => {
            set_phys!("FUEL_CELL_OUTPUT_CURRENT", data.fc_output_current);
            set_phys!("FUEL_CELL_OUTPUT_VOLTAGE", data.fc_output_voltage);
            set_phys!("HYDROGEN_HIGH_PRESSURE", data.h2_high_pressure);
            set_phys!("HYDROGEN_LEAKAGE_SENSOR_VOLTAGE", data.h2_leakage_sensor_voltage);
        }
        "MCU_ANALOG_POWERTRAIN" => {
            set_phys!("SUPERCAPACITOR_VOLTAGE", data.sc_voltage);
            set_phys!("SUPERCAPACITOR_CURRENT", data.sc_current);
            set_phys!("MOTOR_CONTROLLER_SUPPLY_CURRENT", data.mc_supply_current);
            set_phys!("MOTOR_CONTROLLER_SUPPLY_VOLTAGE", data.mc_supply_voltage);
        }
        "MCU_ANALOG_ACCESSORY" => {
            set_phys!("ACCESSORY_BATTERY_CURRENT", data.ab_current);
            set_phys!("ACCESSORY_BATTERY_VOLTAGE", data.ab_voltage);
        }
        "MCU_ANALOG_DRIVE" => {
            set_phys!("RPM", data.rpm);
            set_phys!("SPEED", data.speed);
        }
        "PROTIUM_POWER" => {
            set_phys!("FC_V", data.fc_output_voltage);
            set_phys!("FC_A", data.fc_output_current);
            set_phys!("FC_W", data.fc_w);
            set_phys!("ENERGY", data.energy_wh);
        }
        "SWU_STATUS" => {
            set_u8!("CAN_STATE", data.swu_can_state);
            set_u8!("LAP_NUMBER", data.lap_number);
            set_u32!("LAP_TIME_MS", data.lap_time_ms);
            set_u32!("TOTAL_TIME_MS", data.total_time_ms);
        }
        "LCU_STATUS" => {
            let instance = msg
                .signals
                .get("INSTANCE")
                .map_or(0, |s| s.value.raw.unwrap_or(s.value.physical as i128) as u8);
            let fault = msg
                .signals
                .get("FAULT")
                .is_some_and(|s| s.value.physical > 0.0);
            if instance == 0 {
                data.lcu_front_fault = fault;
            } else {
                data.lcu_back_fault = fault;
            }
        }
        "FCCU_STATE" => {
            set_u8!("STATE", data.fccu_state);
            set_bool!("MAIN_VALVE", data.fccu_main_valve);
            set_bool!("PURGE_VALVE", data.fccu_purge_valve);
            set_bool!("FAN_STATE", data.fccu_fan_state);
            set_u8!("FAN_DUTY", data.fccu_fan_duty);
        }
        "FCCU_VERSION" => {
            let ver = |k: &str| msg.signals.get(k).map_or(0, |s| s.value.physical as u8);
            data.fccu_version = format!(
                "v{}.{}.{}",
                ver("FIRMWARE_MAJOR"),
                ver("FIRMWARE_MINOR"),
                ver("FIRMWARE_PATCH")
            );
            set_u32!("BUILD_ID", data.fccu_build_id);
            set_u8!("VEHICLE_TYPE", data.fccu_vehicle_type);
            set_u8!("FUELCELL_TYPE", data.fccu_fuelcell_type);
        }
        "FCCU_HYDROGEN" => {
            if let Some(s) = msg.signals.get("H2_FLOW") {
                data.h2_flow = s.value.physical;
                let t_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                data.h2_flow_samples.push(FlowSample {
                    t_ms,
                    flow: s.value.physical,
                });
            }
            set_phys!("H2_LP_PRESSURE", data.h2_lp_pressure);
            if let Some(s) = msg.signals.get("H2_HP_PRESSURE") {
                data.h2_hp_pressure = s.value.physical;
                data.h2_high_pressure = s.value.physical;
            }
            set_phys!("LEAKAGE_VOLTAGE", data.fccu_leakage_voltage);
        }
        "FCCU_POWER" => {
            if let Some(s) = msg.signals.get("FC_VOLTAGE") {
                data.fccu_fc_voltage = s.value.physical;
                data.fc_output_voltage = s.value.physical;
            }
            if let Some(s) = msg.signals.get("FC_CURRENT") {
                data.fccu_fc_current = s.value.physical;
                data.fc_output_current = s.value.physical;
            }
            data.fc_w = data.fc_output_voltage * data.fc_output_current;
            set_phys!("DCDC_VOLTAGE", data.fccu_dcdc_voltage);
            set_phys!("DCDC_CURRENT", data.fccu_dcdc_current);
        }
        "FCCU_ENVIRONMENT" => {
            set_phys!("FC_TEMP_C", data.fc_temp);
            set_phys!("AMBIENT_TEMP_C", data.ambient_temp);
            set_phys!("AMBIENT_HUMIDITY", data.ambient_humidity);
            set_phys!("AMBIENT_PRESSURE", data.ambient_pressure);
        }
        "FCCU_CURRENTS" => {
            set_phys!("LOAD_CURRENT", data.fccu_load_current);
            set_phys!("HO_CURRENT_1", data.fccu_ho_current_1);
            set_phys!("HO_CURRENT_2", data.fccu_ho_current_2);
            set_phys!("HO_CURRENT_3", data.fccu_ho_current_3);
        }
        "FCCU_HYDROGEN_TOTAL" => {
            set_phys!("H2_TOTAL_VOLUME", data.h2_total_volume);
        }
        _ => {}
    }
}

// ── CAN receive stream (CAN tab) ──

/// Parses PCAN channel specification (e.g. "1" -> 0x51, "0x52" -> 0x52).
pub fn parse_pcan_channel(v: &str) -> Option<u16> {
    let trimmed = v.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        return u16::from_str_radix(hex, 16).ok();
    }
    match trimmed.parse::<u16>().ok()? {
        0 => None,
        num if num < 0x50 => Some(0x50 + num), // e.g. "1" -> 0x51, "2" -> 0x52
        num => Some(num),
    }
}

fn get_preferred_pcan_channel() -> Option<u16> {
    std::env::var("PCAN_CHANNEL")
        .ok()
        .and_then(|v| parse_pcan_channel(&v))
}

fn set_can_connected(
    app_handle: &AppHandle,
    was_connected: &mut bool,
    connected: bool,
    channel: Option<u16>,
    manual_disconnected: bool,
) {
    if *was_connected != connected {
        let info = if connected {
            let ch = channel.unwrap_or(0);
            CanConnectionInfo {
                connected: true,
                channel,
                channel_label: format_pcan_channel_label(ch),
                baudrate_label: "500 kbit/s".to_string(),
                manual_disconnected: false,
            }
        } else {
            CanConnectionInfo {
                connected: false,
                channel: None,
                channel_label: if manual_disconnected {
                    "Rozłączono ręcznie".to_string()
                } else {
                    "Rozłączono".to_string()
                },
                baudrate_label: "500 kbit/s".to_string(),
                manual_disconnected,
            }
        };
        emit_can_connection_info(app_handle, &info);
        *was_connected = connected;
    }
}

fn disconnect_can(
    app_handle: &AppHandle,
    pcan_holder: &PcanHolder,
    was_connected: &mut bool,
    accumulated: &mut CanReadData,
    system_enable_cyclic: &Arc<AtomicBool>,
    manual_disconnected: bool,
) {
    system_enable_cyclic.store(false, Ordering::SeqCst);
    set_driver(pcan_holder, None);
    set_can_connected(app_handle, was_connected, false, None, manual_disconnected);
    *accumulated = CanReadData::default();
}

fn start_can_stream(
    app_handle: AppHandle,
    pcan_holder: PcanHolder,
    manual_disconnected: Arc<AtomicBool>,
    system_enable_cyclic: Arc<AtomicBool>,
    recorder: RecorderState,
) {
    tauri::async_runtime::spawn(async move {
        println!("[CAN] Pętla obsługi magistrali CAN uruchomiona (ciągłe nasłuchiwanie / auto-reconnect)");

        let parser = create_dbc_parser();
        let mut accumulated = CanReadData::default();
        let mut was_connected = false;
        let mut last_record = Instant::now();
        let mut last_ui_emit = Instant::now();
        let mut last_system_enable_tx = Instant::now();
        const POLL_INTERVAL_MS: u64 = 10; // 100 Hz PCAN polling (preserves every flowmeter frame)
        const RECORD_INTERVAL_MS: u64 = 20; // 50 Hz RAM CSV buffering
        const UI_EMIT_INTERVAL_MS: u64 = 100; // 10 Hz WebView2 UI telemetry refresh (avoids ExecuteScript saturation)

        loop {
            if manual_disconnected.load(Ordering::SeqCst) {
                if was_connected || pcan_holder.read().ok().is_some_and(|g| g.is_some()) {
                    disconnect_can(
                        &app_handle,
                        &pcan_holder,
                        &mut was_connected,
                        &mut accumulated,
                        &system_enable_cyclic,
                        true,
                    );
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }

            let driver_opt = pcan_holder.read().ok().and_then(|guard| guard.clone());

            let driver = match driver_opt {
                Some(d) => {
                    if !d.is_hardware_ok() {
                        eprintln!("[CAN] Wykryto fizyczne odłączenie adaptera PCAN-USB (sprawdzenie sprzętowe)");
                        disconnect_can(
                            &app_handle,
                            &pcan_holder,
                            &mut was_connected,
                            &mut accumulated,
                            &system_enable_cyclic,
                            false,
                        );
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                    d
                }
                None => {
                    // Brak adaptera — ciągłe nasłuchiwanie USB w tle (auto-reconnect)
                    match PcanDriver::new_auto(get_preferred_pcan_channel(), PCAN_BAUD_500K) {
                        Ok(new_driver) => {
                            let ch = new_driver.channel();
                            println!(
                                "[CAN] Automatycznie wykryto i połączono adapter PCAN-USB (kanał 0x{:02X})!",
                                ch
                            );
                            let arc_driver = Arc::new(new_driver);
                            set_driver(&pcan_holder, Some(arc_driver.clone()));
                            let info = CanConnectionInfo {
                                connected: true,
                                channel: Some(ch),
                                channel_label: format_pcan_channel_label(ch),
                                baudrate_label: "500 kbit/s".to_string(),
                                manual_disconnected: false,
                            };
                            emit_can_connection_info(&app_handle, &info);
                            was_connected = true;
                            arc_driver
                        }
                        Err(_) => {
                            set_can_connected(&app_handle, &mut was_connected, false, None, false);
                            tokio::time::sleep(Duration::from_millis(500)).await;
                            continue;
                        }
                    }
                }
            };

            set_can_connected(&app_handle, &mut was_connected, true, Some(driver.channel()), false);

            let prev_fccu_state = (
                accumulated.fccu_state,
                accumulated.fccu_main_valve,
                accumulated.fccu_purge_valve,
                accumulated.fccu_fan_state,
                accumulated.fccu_fan_duty,
            );
            let mut frames_read = 0u32;
            let mut hardware_lost = false;
            loop {
                match driver.read() {
                    Ok(Some(msg)) => {
                        let can_id = msg.id & 0x1FFFFFFF; // mask to 29-bit
                        let len = (msg.len as usize).min(msg.data.len());
                        decode_can_frame(&parser, &mut accumulated, can_id, &msg.data[..len]);
                        frames_read += 1;
                        if frames_read >= 500 {
                            break;
                        }
                    }
                    Ok(None) => break, // buffer empty
                    Err(err) => {
                        if !is_status_hardware_ok(err) || !driver.is_hardware_ok() {
                            eprintln!("[CAN] Błąd odczytu 0x{:05X} — adapter odłączony!", err);
                            hardware_lost = true;
                        } else {
                            eprintln!("[CAN] Ostrzeżenie magistrali CAN: 0x{:05X}", err);
                        }
                        break;
                    }
                }
            }
            let fccu_state_changed = (
                accumulated.fccu_state,
                accumulated.fccu_main_valve,
                accumulated.fccu_purge_valve,
                accumulated.fccu_fan_state,
                accumulated.fccu_fan_duty,
            ) != prev_fccu_state;

            if !hardware_lost
                && system_enable_cyclic.load(Ordering::SeqCst)
                && last_system_enable_tx.elapsed() >= Duration::from_millis(SYSTEM_ENABLE_CYCLE_MS)
            {
                if let Err(err) = driver.write(0x510, &[0x01]) {
                    if !is_status_hardware_ok(err) || !driver.is_hardware_ok() {
                        eprintln!(
                            "[CAN TX] Błąd cyklicznego wysyłania FCCU_SYSTEM_ENABLE (0x510): 0x{:05X} — adapter odłączony!",
                            err
                        );
                        hardware_lost = true;
                    } else {
                        eprintln!(
                            "[CAN TX] Ostrzeżenie przy cyklicznym wysyłaniu FCCU_SYSTEM_ENABLE (0x510): 0x{:05X}",
                            err
                        );
                    }
                }
                last_system_enable_tx = Instant::now();
            }

            if hardware_lost {
                disconnect_can(
                    &app_handle,
                    &pcan_holder,
                    &mut was_connected,
                    &mut accumulated,
                    &system_enable_cyclic,
                    false,
                );
                tokio::time::sleep(Duration::from_millis(500)).await;
            } else {
                if last_record.elapsed() >= Duration::from_millis(RECORD_INTERVAL_MS) {
                    recorder.record_can_sample(&accumulated);
                    last_record = Instant::now();
                }
                if fccu_state_changed
                    || last_ui_emit.elapsed() >= Duration::from_millis(UI_EMIT_INTERVAL_MS)
                {
                    let _ = app_handle.emit("can-data-update", accumulated.clone());
                    accumulated.h2_flow_samples.clear();
                    last_ui_emit = Instant::now();
                }
                tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;
            }
        }
    });
}

// ── Pure encoding & validation helpers ──

/// Encodes an FCCU toggle command into `(can_id, message_name, payload)`.
pub fn encode_fccu_command(
    command_type: &str,
    state: bool,
) -> Result<(u32, &'static str, [u8; 1]), String> {
    let (can_id, name) = match command_type {
        "system_enable" => (0x510u32, "FCCU_SYSTEM_ENABLE"),
        "main_valve" => (0x511, "FCCU_MAIN_VALVE_COMMAND"),
        "manual_purge" => (0x512, "FCCU_MANUAL_PURGE"),
        "fan_on" => (0x513, "FCCU_FAN"),
        _ => return Err(format!("Nieznana komenda FCCU: {}", command_type)),
    };
    Ok((can_id, name, [state as u8]))
}

/// Encodes `FCCU_FAN (0x513)` 2-byte frame (`CMD_FAN_ON` at bit 0, `CMD_FAN_DUTY` 0..=100% at byte 1).
pub fn encode_fccu_fan(state: bool, duty: u8) -> (u32, &'static str, [u8; 2]) {
    (0x513, "FCCU_FAN", [state as u8, duty.min(100)])
}

/// Encodes FCCU fan & purge valve settings into `(FCCU_FAN_SETTINGS 0x520, FCCU_VALVE_SETTINGS 0x521)` payloads.
pub fn encode_fccu_settings(
    fan_mode: u8,
    purge_interval: u16,
    p_gain: u16,
    i_gain: u16,
    d_gain: u16,
) -> ([u8; 8], [u8; 4]) {
    let [p0, p1] = p_gain.to_le_bytes();
    let [i0, i1] = i_gain.to_le_bytes();
    let [d0, d1] = d_gain.to_le_bytes();
    let [pi0, pi1] = purge_interval.to_le_bytes();

    (
        [fan_mode & 0x03, 0x00, p0, p1, i0, i1, d0, d1],
        [pi0, pi1, 100u8, 0x00],
    )
}

/// Encodes vehicle lighting flags into the `MCU_LIGHTING (0x400)` single-byte payload.
pub fn encode_lighting(
    headlight: bool,
    position_light: bool,
    brake_light: bool,
    left_indicator: bool,
    right_indicator: bool,
    hazard: bool,
) -> u8 {
    (headlight as u8)
        | ((position_light as u8) << 1)
        | ((brake_light as u8) << 2)
        | ((left_indicator as u8) << 3)
        | ((right_indicator as u8) << 4)
        | ((hazard as u8) << 5)
}

/// Executes `FCCU_FAN (0x513)` transmission with explicit `CMD_FAN_ON` and `CMD_FAN_DUTY` (`0..=100%`).
pub fn execute_fccu_fan(state: bool, duty: u8, can_state: &CanState) -> Result<String, String> {
    let (can_id, name, payload) = encode_fccu_fan(state, duty);
    let clamped_duty = payload[1];
    let state_label = if state { "ON" } else { "OFF" };
    println!(
        "[CAN TX] {} (0x{:08X}): [0x{:02X}, 0x{:02X}] → {} ({}%)",
        name, can_id, payload[0], clamped_duty, state_label, clamped_duty
    );

    let driver = can_state
        .driver()
        .ok_or_else(|| "Brak adaptera PCAN-USB — ramka nie została wysłana".to_string())?;
    driver
        .write(can_id, &payload)
        .map_err(|e| format!("CAN write error 0x{:05X} for {}", e, name))?;

    Ok(format!("{} → {} ({}%)", name, state_label, clamped_duty))
}

/// Executes FCCU command transmission against shared `CanState`.
pub fn execute_fccu_command(
    command_type: &str,
    state: bool,
    can_state: &CanState,
) -> Result<String, String> {
    if command_type == "fan_on" {
        return execute_fccu_fan(state, if state { 100 } else { 0 }, can_state);
    }

    let (can_id, name, payload) = encode_fccu_command(command_type, state)?;
    let state_label = if state { "ON" } else { "OFF" };

    if command_type == "system_enable" && !state {
        can_state.system_enable_cyclic.store(false, Ordering::SeqCst);
    }

    println!(
        "[CAN TX] {} (0x{:08X}): [0x{:02X}] → {}",
        name, can_id, payload[0], state_label
    );

    let driver = can_state
        .driver()
        .ok_or_else(|| "Brak adaptera PCAN-USB — ramka nie została wysłana".to_string())?;
    driver
        .write(can_id, &payload)
        .map_err(|e| format!("CAN write error 0x{:05X} for {}", e, name))?;

    if command_type == "system_enable" && state {
        can_state.system_enable_cyclic.store(true, Ordering::SeqCst);
        return Ok(format!(
            "{} → {} (cyklicznie co {} ms)",
            name, state_label, SYSTEM_ENABLE_CYCLE_MS
        ));
    }

    Ok(format!("{} → {}", name, state_label))
}

/// Executes FCCU fan & valve settings transmission against shared `CanState`.
pub fn execute_fccu_settings(
    fan_mode: u8,
    purge_interval: u16,
    p_gain: u16,
    i_gain: u16,
    d_gain: u16,
    can_state: &CanState,
) -> Result<String, String> {
    let (fan_data, valve_data) =
        encode_fccu_settings(fan_mode, purge_interval, p_gain, i_gain, d_gain);

    println!(
        "[CAN TX] FCCU_FAN_SETTINGS (0x520): {:02X?}  (fan_mode={}, P={}, I={}, D={})",
        fan_data, fan_mode, p_gain, i_gain, d_gain
    );
    println!(
        "[CAN TX] FCCU_VALVE_SETTINGS (0x521): {:02X?}  (purge_interval={}s, duration=100ms)",
        valve_data, purge_interval
    );

    let driver = can_state
        .driver()
        .ok_or_else(|| "Brak adaptera PCAN-USB — ustawienia nie zostały wysłane".to_string())?;
    driver
        .write(0x520, &fan_data)
        .map_err(|e| format!("CAN write error 0x{:05X} for FCCU_FAN_SETTINGS (0x520)", e))?;
    driver
        .write(0x521, &valve_data)
        .map_err(|e| format!("CAN write error 0x{:05X} for FCCU_VALVE_SETTINGS (0x521)", e))?;

    Ok(format!(
        "Wysłano FCCU Settings: fan_mode={}, purge={}s, PID=({},{},{})",
        fan_mode, purge_interval, p_gain, i_gain, d_gain
    ))
}

/// Executes lighting frame transmission against shared `CanState`.
pub fn execute_lighting(
    headlight: bool,
    position_light: bool,
    brake_light: bool,
    left_indicator: bool,
    right_indicator: bool,
    hazard: bool,
    can_state: &CanState,
) -> Result<String, String> {
    let byte0 = encode_lighting(
        headlight,
        position_light,
        brake_light,
        left_indicator,
        right_indicator,
        hazard,
    );

    println!(
        "[CAN TX] MCU_LIGHTING (0x400): [0x{:02X}]  H={} P={} B={} L={} R={} Hz={}",
        byte0, headlight, position_light, brake_light, left_indicator, right_indicator, hazard
    );

    let driver = can_state
        .driver()
        .ok_or_else(|| "Brak adaptera PCAN-USB — oświetlenie nie zostało wysłane".to_string())?;
    driver
        .write(0x400, &[byte0])
        .map_err(|e| format!("CAN write error 0x{:05X} for MCU_LIGHTING", e))?;

    Ok(format!(
        "Wysłano Lighting: H={} P={} B={} L={} R={} Hz={}",
        headlight, position_light, brake_light, left_indicator, right_indicator, hazard
    ))
}

/// Reads current CAN hardware connectivity from `CanState`.
pub fn read_can_status(can_state: &CanState) -> bool {
    can_state
        .holder
        .read()
        .map(|guard| guard.as_ref().is_some_and(|driver| driver.is_hardware_ok()))
        .unwrap_or(false)
}

/// Validates and persists updated DB configuration:
/// - non-secret fields to the single JSON config file in the user's config directory
/// - password to the OS credential store (preserving existing secret when left blank)
pub fn apply_db_config(
    input: SaveDbConfigInput,
    state: &DbConfigState,
) -> Result<String, String> {
    let existing_password = state.tx.borrow().password.clone();
    let new_password_provided = input
        .password
        .as_deref()
        .is_some_and(|p| !p.is_empty());

    let effective_password = if input.clear_password {
        String::new()
    } else if new_password_provided {
        input.password.unwrap_or_default()
    } else {
        existing_password
    };

    let normalized = DbConfig {
        host: input.host.trim().to_string(),
        port: input.port,
        user: input.user.trim().to_string(),
        password: effective_password,
        dbname: input.dbname.trim().to_string(),
        tls_mode: input.tls_mode,
    };
    validate_db_config(&normalized)?;

    save_persisted_db_config(&state.config_path, &PersistedDbConfig::from(&normalized))?;

    if input.clear_password {
        state.cred_store.delete_password()?;
    } else if new_password_provided {
        state.cred_store.set_password(&normalized.password)?;
    }

    state.manual_disconnected.store(false, Ordering::SeqCst);
    let _ = state.tx.send(normalized);
    Ok("Dane zapisane pomyślnie (hasło w systemowym magazynie poświadczeń). Trwa łączenie z bazą...".to_string())
}

/// One-time migration of legacy `localStorage` DB configuration sent from the frontend.
/// Stores non-secret fields in the single user config file (if not yet present)
/// and moves any plaintext password to the OS credential store (if not yet present).
pub fn migrate_legacy_db_config_state(
    legacy: LegacyDbConfigInput,
    state: &DbConfigState,
) -> Result<bool, String> {
    let mut next_cfg = state.tx.borrow().clone();
    let mut migrated = false;

    if !state.config_path.exists() {
        let has_any = legacy.host.is_some()
            || legacy.port.is_some()
            || legacy.user.is_some()
            || legacy.dbname.is_some();
        if has_any {
            let defaults = DbConfig::default();
            let host = legacy
                .host
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&defaults.host)
                .to_string();
            let port = legacy.port.filter(|&p| p > 0).unwrap_or(defaults.port);
            let user = legacy
                .user
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&defaults.user)
                .to_string();
            let dbname = legacy
                .dbname
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&defaults.dbname)
                .to_string();
            let mut tls_mode = legacy.tls_mode.unwrap_or(DbTlsMode::Auto);
            if !is_local_host(&host) && tls_mode == DbTlsMode::Disable {
                tls_mode = DbTlsMode::Auto;
            }

            let candidate = DbConfig {
                host,
                port,
                user,
                password: next_cfg.password.clone(),
                dbname,
                tls_mode,
            };
            if validate_db_config(&candidate).is_ok() {
                save_persisted_db_config(
                    &state.config_path,
                    &PersistedDbConfig::from(&candidate),
                )?;
                next_cfg = candidate;
                migrated = true;
            }
        }
    }

    let existing_pw = state.cred_store.get_password()?.unwrap_or_default();
    if existing_pw.is_empty() {
        if let Some(pw) = legacy.password.filter(|p| !p.is_empty()) {
            state.cred_store.set_password(&pw)?;
            next_cfg.password = pw;
            migrated = true;
        }
    }

    if migrated {
        let _ = state.tx.send(next_cfg);
    }

    Ok(migrated)
}

/// Disconnects the PostgreSQL background stream and prevents automatic reconnect until reconnected.
pub fn disconnect_db_state(state: &DbConfigState) -> DbStatus {
    state.manual_disconnected.store(true, Ordering::SeqCst);
    state.tx.send_modify(|_| {});
    let status = DbStatus {
        connected: false,
        message: "Rozłączono ręcznie".to_string(),
    };
    if let Ok(mut guard) = state.status.write() {
        *guard = status.clone();
    }
    status
}

/// Resumes the PostgreSQL background stream with the current configuration.
pub fn reconnect_db_state(state: &DbConfigState) {
    state.manual_disconnected.store(false, Ordering::SeqCst);
    state.tx.send_modify(|_| {});
}

// ── CAN send commands ──

/// Send a single FCCU command (instant toggle).
/// command_type: "system_enable" | "main_valve" | "manual_purge" | "fan_on"
/// state: true = ON (0x01), false = OFF (0x00)
#[tauri::command]
async fn send_fccu_command(
    command_type: String,
    state: bool,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    execute_fccu_command(&command_type, state, &can_state)
}

/// Send `FCCU_FAN (0x80000513 → 0x513)` with `CMD_FAN_ON` and `CMD_FAN_DUTY` (`0..=100%`).
#[tauri::command]
async fn send_fccu_fan(
    state: bool,
    duty: u8,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    execute_fccu_fan(state, duty, &can_state)
}

/// Send FCCU settings
/// DBC messages: FCCU_FAN_SETTINGS (0x80000520 → 0x520) and FCCU_VALVE_SETTINGS (0x80000521 → 0x521)
#[tauri::command]
async fn send_fccu_settings(
    fan_mode: u8,
    purge_interval: u16,
    p_gain: u16,
    i_gain: u16,
    d_gain: u16,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    execute_fccu_settings(
        fan_mode,
        purge_interval,
        p_gain,
        i_gain,
        d_gain,
        &can_state,
    )
}

/// Send MCU lighting commands
/// DBC message: MCU_LIGHTING (0x80000400 → 0x400)
#[tauri::command]
async fn send_lighting(
    headlight: bool,
    position_light: bool,
    brake_light: bool,
    left_indicator: bool,
    right_indicator: bool,
    hazard: bool,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    execute_lighting(
        headlight,
        position_light,
        brake_light,
        left_indicator,
        right_indicator,
        hazard,
        &can_state,
    )
}

#[tauri::command]
async fn get_can_status(can_state: State<'_, CanState>) -> Result<bool, String> {
    Ok(read_can_status(&can_state))
}

#[tauri::command]
async fn get_can_connection_info(can_state: State<'_, CanState>) -> Result<CanConnectionInfo, String> {
    Ok(read_can_connection_info(&can_state))
}

#[tauri::command]
async fn disconnect_pcan<R: Runtime>(
    app_handle: AppHandle<R>,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    can_state.manual_disconnected.store(true, Ordering::SeqCst);
    can_state.system_enable_cyclic.store(false, Ordering::SeqCst);
    set_driver(&can_state.holder, None);
    let info = CanConnectionInfo {
        connected: false,
        channel: None,
        channel_label: "Rozłączono ręcznie".to_string(),
        baudrate_label: "500 kbit/s".to_string(),
        manual_disconnected: true,
    };
    emit_can_connection_info(&app_handle, &info);
    Ok("Rozłączono adapter PCAN-USB".to_string())
}

#[tauri::command]
async fn reconnect_pcan<R: Runtime>(
    app_handle: AppHandle<R>,
    can_state: State<'_, CanState>,
) -> Result<String, String> {
    can_state.manual_disconnected.store(false, Ordering::SeqCst);
    match PcanDriver::new_auto(get_preferred_pcan_channel(), PCAN_BAUD_500K) {
        Ok(driver) => {
            let ch = driver.channel();
            let label = format_pcan_channel_label(ch);
            set_driver(&can_state.holder, Some(Arc::new(driver)));
            let info = CanConnectionInfo {
                connected: true,
                channel: Some(ch),
                channel_label: label.clone(),
                baudrate_label: "500 kbit/s".to_string(),
                manual_disconnected: false,
            };
            emit_can_connection_info(&app_handle, &info);
            Ok(format!("Połączono z adapterem PCAN-USB ({})", label))
        }
        Err(e) => {
            set_driver(&can_state.holder, None);
            let info = CanConnectionInfo::default();
            emit_can_connection_info(&app_handle, &info);
            Err(format!("Nie wykryto adaptera PCAN-USB: {}", e))
        }
    }
}

#[tauri::command]
fn get_db_config(state: State<'_, DbConfigState>) -> DbConfigPublic {
    DbConfigPublic::from(&*state.tx.borrow())
}

#[tauri::command]
fn get_db_status(state: State<'_, DbConfigState>) -> DbStatus {
    state
        .status
        .read()
        .map(|s| s.clone())
        .unwrap_or_else(|_| DbStatus {
            connected: false,
            message: "Nieznany".to_string(),
        })
}

#[tauri::command]
async fn save_db_config(
    config: SaveDbConfigInput,
    state: State<'_, DbConfigState>,
) -> Result<String, String> {
    apply_db_config(config, &state)
}

#[tauri::command]
async fn migrate_legacy_db_config(
    legacy: LegacyDbConfigInput,
    state: State<'_, DbConfigState>,
) -> Result<bool, String> {
    migrate_legacy_db_config_state(legacy, &state)
}

#[tauri::command]
async fn disconnect_db<R: Runtime>(
    app_handle: AppHandle<R>,
    state: State<'_, DbConfigState>,
) -> Result<String, String> {
    let status = disconnect_db_state(&state);
    let _ = app_handle.emit("db-connection-status", status);
    Ok("Rozłączono połączenie z bazą PostgreSQL".to_string())
}

#[tauri::command]
async fn reconnect_db(state: State<'_, DbConfigState>) -> Result<String, String> {
    reconnect_db_state(&state);
    Ok("Trwa ponowne łączenie z bazą...".to_string())
}

// ── CSV telemetry recording & ride history commands ──

#[tauri::command]
async fn get_recording_status(recorder: State<'_, RecorderState>) -> Result<RecordingStatus, String> {
    Ok(recorder.status())
}

#[tauri::command]
async fn get_recording_sample_count(recorder: State<'_, RecorderState>) -> Result<u64, String> {
    Ok(recorder.sample_count())
}

#[tauri::command]
async fn start_recording(
    source: String,
    recorder: State<'_, RecorderState>,
) -> Result<RecordingStatus, String> {
    let rec = recorder.inner().clone();
    tokio::task::spawn_blocking(move || rec.start_recording(&source))
        .await
        .map_err(|e| format!("Błąd uruchamiania bufora CSV: {}", e))?
}

#[tauri::command]
async fn stop_recording(
    recorder: State<'_, RecorderState>,
) -> Result<RecordingStatus, String> {
    let rec = recorder.inner().clone();
    tokio::task::spawn_blocking(move || rec.stop_recording())
        .await
        .map_err(|e| format!("Błąd zapisu bufora CSV: {}", e))?
}

#[tauri::command]
async fn set_recording_dir(
    path: String,
    recorder: State<'_, RecorderState>,
) -> Result<RecordingStatus, String> {
    let rec = recorder.inner().clone();
    tokio::task::spawn_blocking(move || rec.set_save_dir(path))
        .await
        .map_err(|e| format!("Błąd zmiany folderu zapisu: {}", e))?
}

#[tauri::command]
async fn pick_recording_dir(
    recorder: State<'_, RecorderState>,
) -> Result<Option<RecordingStatus>, String> {
    let rec = recorder.inner().clone();
    let initial = rec.save_dir_path();
    let picked = tokio::task::spawn_blocking(move || pick_folder_native(Some(&initial)))
        .await
        .map_err(|e| format!("Błąd wątku wyboru folderu: {}", e))??;

    match picked {
        Some(dir) => {
            let status = tokio::task::spawn_blocking(move || rec.set_save_dir(dir))
                .await
                .map_err(|e| format!("Błąd zmiany folderu zapisu: {}", e))??;
            Ok(Some(status))
        }
        None => Ok(None),
    }
}

#[tauri::command]
async fn open_recording_dir(recorder: State<'_, RecorderState>) -> Result<(), String> {
    let dir = recorder.save_dir_path();
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Nie udało się utworzyć folderu '{}': {}", dir.display(), e))?;

        #[cfg(target_os = "windows")]
        {
            std::process::Command::new("explorer.exe")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("Nie udało się otworzyć folderu: {}", e))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("Nie udało się otworzyć folderu: {}", e))?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(&dir)
                .spawn()
                .map_err(|e| format!("Nie udało się otworzyć folderu: {}", e))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("Błąd otwierania folderu: {}", e))?
}

#[tauri::command]
async fn list_rides(recorder: State<'_, RecorderState>) -> Result<Vec<RideSummary>, String> {
    let rec = recorder.inner().clone();
    tokio::task::spawn_blocking(move || rec.list_rides())
        .await
        .map_err(|e| format!("Błąd odczytu listy przejazdów: {}", e))?
}

#[tauri::command]
async fn load_ride_data(
    file_path: String,
    max_points: Option<usize>,
) -> Result<RideData, String> {
    let limit = max_points.unwrap_or(2500);
    tokio::task::spawn_blocking(move || load_ride_from_path(std::path::Path::new(&file_path), limit))
        .await
        .map_err(|e| format!("Błąd odczytu pliku przejazdu: {}", e))?
}

#[tauri::command]
async fn delete_ride(file_path: String, recorder: State<'_, RecorderState>) -> Result<(), String> {
    let rec = recorder.inner().clone();
    tokio::task::spawn_blocking(move || rec.delete_ride(&file_path))
        .await
        .map_err(|e| format!("Błąd usuwania pliku: {}", e))?
}

/// Registers all application Tauri IPC command handlers onto any runtime builder (Wry or MockRuntime).
pub fn register_app_handlers<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        send_fccu_command,
        send_fccu_fan,
        send_fccu_settings,
        send_lighting,
        get_db_config,
        get_db_status,
        save_db_config,
        migrate_legacy_db_config,
        disconnect_db,
        reconnect_db,
        get_can_status,
        get_can_connection_info,
        disconnect_pcan,
        reconnect_pcan,
        get_recording_status,
        get_recording_sample_count,
        start_recording,
        stop_recording,
        set_recording_dir,
        pick_recording_dir,
        open_recording_dir,
        list_rides,
        load_ride_data,
        delete_ride,
    ])
}

// ── App entry point ──

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    register_app_handlers(
        tauri::Builder::default()
            .plugin(tauri_plugin_opener::init())
            .plugin(tauri_plugin_process::init()),
    )
        .setup(move |app| {
            #[cfg(desktop)]
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;

            let app_cfg_dir = app.path().app_config_dir().ok();
            let db_config_path = resolve_db_config_path(app_cfg_dir.clone());
            let cred_store: Arc<dyn CredentialStore> = Arc::new(OsKeyringStore::default());
            let initial_db_cfg = load_or_migrate_db_config(
                &db_config_path,
                &default_legacy_env_paths(),
                cred_store.as_ref(),
            );

            // Load any remaining non-secret environment variables (e.g. PCAN_CHANNEL, DBC_FILE_PATH)
            // after PG_* credentials have been migrated and scrubbed from legacy .env files.
            dotenvy::dotenv().ok();

            let (config_tx, config_rx) = tokio::sync::watch::channel(initial_db_cfg);
            let db_status = Arc::new(RwLock::new(DbStatus {
                connected: false,
                message: "Inicjalizacja połączenia...".to_string(),
            }));
            let db_manual_disconnected = Arc::new(AtomicBool::new(false));
            let db_state = DbConfigState {
                tx: config_tx,
                status: db_status.clone(),
                manual_disconnected: db_manual_disconnected.clone(),
                config_path: db_config_path,
                cred_store,
            };
            app.manage(db_state);

            let default_rec_dir = resolve_default_save_dir(app.path().document_dir().ok());
            let rec_cfg_path = app_cfg_dir.map(|d| d.join("recorder_config.json"));
            let recorder_state = RecorderState::new(default_rec_dir, rec_cfg_path);
            app.manage(recorder_state.clone());

            start_pg_stream(
                app.handle().clone(),
                config_rx,
                db_status,
                db_manual_disconnected,
                recorder_state.clone(),
            );

            // Try to initialize PCAN-USB adapter (auto-detect free channel or read PCAN_CHANNEL env var)
            let pcan_initial = match PcanDriver::new_auto(get_preferred_pcan_channel(), PCAN_BAUD_500K) {
                Ok(driver) => {
                    println!(
                        "[PCAN] Adapter PCAN-USB (kanał 0x{:02X}) gotowy do pracy!",
                        driver.channel()
                    );
                    Some(Arc::new(driver))
                }
                Err(e) => {
                    eprintln!("[PCAN] Nie udało się zainicjalizować adaptera: {}", e);
                    eprintln!("[PCAN] Zakładka CAN będzie nieaktywna (brak odczytu/zapisu).");
                    None
                }
            };

            let pcan_holder = Arc::new(RwLock::new(pcan_initial));
            let can_manual_disconnected = Arc::new(AtomicBool::new(false));
            let can_state = CanState::new(
                pcan_holder.clone(),
                can_manual_disconnected.clone(),
            );
            let system_enable_cyclic = can_state.system_enable_cyclic.clone();

            // Manage PCAN state for commands
            app.manage(can_state);

            // Start CAN receive stream
            start_can_stream(
                app.handle().clone(),
                pcan_holder,
                can_manual_disconnected,
                system_enable_cyclic,
                recorder_state,
            );

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dbc_parser_loading_and_decoding() {
        let parser = create_dbc_parser();
        assert!(!parser.msg_defs().is_empty(), "DBC parser should load messages");

        let mut data = CanReadData::default();

        // MCU_ANALOG_FUEL_CELL (0x104): current=15.2A, voltage=25.0V, pressure=300.0 bar
        let mut payload = [0u8; 8];
        payload[0..2].copy_from_slice(&15200i16.to_le_bytes());
        payload[2..4].copy_from_slice(&25000i16.to_le_bytes());
        payload[4..6].copy_from_slice(&3000u16.to_le_bytes());
        decode_can_frame(&parser, &mut data, 0x104, &payload);

        assert!((data.fc_output_current - 15.2).abs() < 1e-3);
        assert!((data.fc_output_voltage - 25.0).abs() < 1e-3);
        assert!((data.h2_high_pressure - 300.0).abs() < 1e-3);

        // FCCU_STATE (0x500): state=2 (RUNNING), main_valve=1, fan=1, fan_duty=75
        let state_byte = 2 | (1 << 4) | (1 << 6);
        let payload2 = [state_byte, 75u8, 0, 0, 0, 0, 0, 0];
        decode_can_frame(&parser, &mut data, 0x500, &payload2);

        assert_eq!(data.fccu_state, 2);
        assert!(data.fccu_main_valve);
        assert!(!data.fccu_purge_valve);
        assert!(data.fccu_fan_state);
        assert_eq!(data.fccu_fan_duty, 75);
    }

    #[test]
    fn test_decode_all_remaining_dbc_frames() {
        let parser = create_dbc_parser();
        let mut data = CanReadData::default();

        // MCU_STATE (0x100): status=3, vehicle_type=1, motor_controller_enabled (bit 14), main_valve_enabled (bit 15)
        let mcu_byte0 = (1u8 << 4) | 3u8;
        let mcu_byte1 = (1u8 << 6) | (1u8 << 7);
        decode_can_frame(&parser, &mut data, 0x100, &[mcu_byte0, mcu_byte1]);
        assert_eq!(data.mcu_status, 3);
        assert_eq!(data.vehicle_type, 1);
        assert!(data.motor_controller_enabled);
        assert!(data.main_valve_enabled);

        // MCU_ANALOG_POWERTRAIN (0x105)
        let mut pt = [0u8; 8];
        pt[0..2].copy_from_slice(&28500i16.to_le_bytes()); // SC V: 28.5 V
        pt[2..4].copy_from_slice(&1230i16.to_le_bytes());  // SC A: 12.3 A
        pt[4..6].copy_from_slice(&8400i16.to_le_bytes());  // MC A: 8.4 A
        pt[6..8].copy_from_slice(&31200i16.to_le_bytes()); // MC V: 31.2 V
        decode_can_frame(&parser, &mut data, 0x105, &pt);
        assert!((data.sc_voltage - 28.5).abs() < 1e-3);
        assert!((data.sc_current - 12.3).abs() < 1e-2);
        assert!((data.mc_supply_current - 8.4).abs() < 1e-3);
        assert!((data.mc_supply_voltage - 31.2).abs() < 1e-3);

        // MCU_ANALOG_ACCESSORY (0x106)
        let mut acc = [0u8; 4];
        acc[0..2].copy_from_slice(&2150i16.to_le_bytes());  // 2.15 A
        acc[2..4].copy_from_slice(&12600i16.to_le_bytes()); // 12.6 V
        decode_can_frame(&parser, &mut data, 0x106, &acc);
        assert!((data.ab_current - 2.15).abs() < 1e-3);
        assert!((data.ab_voltage - 12.6).abs() < 1e-3);

        // MCU_ANALOG_DRIVE (0x107)
        let mut drv = [0u8; 4];
        drv[0..2].copy_from_slice(&3200u16.to_le_bytes()); // 3200 rpm
        drv[2..4].copy_from_slice(&4250u16.to_le_bytes()); // 42.5 km/h
        decode_can_frame(&parser, &mut data, 0x107, &drv);
        assert!((data.rpm - 3200.0).abs() < 1e-3);
        assert!((data.speed - 42.5).abs() < 1e-2);

        // PROTIUM_POWER (0x200)
        let mut prot = [0u8; 8];
        prot[0..2].copy_from_slice(&4750i16.to_le_bytes()); // 47.5 V
        prot[2..4].copy_from_slice(&1050i16.to_le_bytes()); // 10.5 A
        prot[4..6].copy_from_slice(&499i16.to_le_bytes());  // 499 W
        prot[6..8].copy_from_slice(&120u16.to_le_bytes());  // 120 Wh
        decode_can_frame(&parser, &mut data, 0x200, &prot);
        assert!((data.fc_output_voltage - 47.5).abs() < 1e-2);
        assert!((data.fc_output_current - 10.5).abs() < 1e-2);
        assert!((data.fc_w - 499.0).abs() < 1e-3);
        assert!((data.energy_wh - 120.0).abs() < 1e-3);

        // FCCU_VERSION (0x501)
        decode_can_frame(&parser, &mut data, 0x501, &[2, 4, 15, 0x34, 0x12, 0x00, 2, 1]);
        assert_eq!(data.fccu_version, "v2.4.15");
        assert_eq!(data.fccu_build_id, 0x1234);
        assert_eq!(data.fccu_vehicle_type, 2);
        assert_eq!(data.fccu_fuelcell_type, 1);

        // FCCU_HYDROGEN (0x502)
        let mut h2 = [0u8; 8];
        h2[0..2].copy_from_slice(&1234u16.to_le_bytes()); // 12.34 Ln/min
        h2[2..4].copy_from_slice(&150u16.to_le_bytes());  // 1.50 bar LP
        h2[4..6].copy_from_slice(&28500u16.to_le_bytes()); // 285.00 bar HP
        h2[6..8].copy_from_slice(&125i16.to_le_bytes());  // 1.25 V leakage
        decode_can_frame(&parser, &mut data, 0x502, &h2);
        assert!((data.h2_flow - 12.34).abs() < 1e-2);
        assert!((data.h2_lp_pressure - 1.5).abs() < 1e-2);
        assert!((data.h2_hp_pressure - 285.0).abs() < 1e-2);
        assert!((data.h2_high_pressure - 285.0).abs() < 1e-2);
        assert!((data.fccu_leakage_voltage - 1.25).abs() < 1e-2);

        // FCCU_HYDROGEN_TOTAL (0x506)
        let mut h2_tot = [0u8; 4];
        h2_tot[0..4].copy_from_slice(&45678u32.to_le_bytes()); // 456.78 Ln
        decode_can_frame(&parser, &mut data, 0x506, &h2_tot);
        assert!((data.h2_total_volume - 456.78).abs() < 1e-2);

        // FCCU_POWER (0x503) — also calculates fc_w = V * A
        let mut fpow = [0u8; 8];
        fpow[0..2].copy_from_slice(&4500i16.to_le_bytes()); // 45.0 V
        fpow[2..4].copy_from_slice(&1000i16.to_le_bytes()); // 10.0 A
        fpow[4..6].copy_from_slice(&2400i16.to_le_bytes()); // 24.0 V
        fpow[6..8].copy_from_slice(&500i16.to_le_bytes());  // 5.0 A
        decode_can_frame(&parser, &mut data, 0x503, &fpow);
        assert!((data.fccu_fc_voltage - 45.0).abs() < 1e-2);
        assert!((data.fccu_fc_current - 10.0).abs() < 1e-2);
        assert!((data.fc_w - 450.0).abs() < 1e-2);
        assert!((data.fccu_dcdc_voltage - 24.0).abs() < 1e-2);
        assert!((data.fccu_dcdc_current - 5.0).abs() < 1e-2);

        // FCCU_ENVIRONMENT (0x504)
        let mut env = [0u8; 8];
        env[0..2].copy_from_slice(&5525i16.to_le_bytes()); // 55.25 C
        env[2..4].copy_from_slice(&2250i16.to_le_bytes()); // 22.50 C
        env[4..6].copy_from_slice(&4810u16.to_le_bytes()); // 48.10 %
        env[6..8].copy_from_slice(&50025u16.to_le_bytes()); // 500.25 hPa
        decode_can_frame(&parser, &mut data, 0x504, &env);
        assert!((data.fc_temp - 55.25).abs() < 1e-2);
        assert!((data.ambient_temp - 22.50).abs() < 1e-2);
        assert!((data.ambient_humidity - 48.10).abs() < 1e-2);
        assert!((data.ambient_pressure - 500.25).abs() < 1e-2);

        // FCCU_CURRENTS (0x505)
        let mut curr = [0u8; 8];
        curr[0..2].copy_from_slice(&1550i16.to_le_bytes()); // 15.50 A load
        curr[2..4].copy_from_slice(&320i16.to_le_bytes());  // 3.20 A HO1
        curr[4..6].copy_from_slice(&410i16.to_le_bytes());  // 4.10 A HO2
        curr[6..8].copy_from_slice(&(-150i16).to_le_bytes()); // -1.50 A HO3
        decode_can_frame(&parser, &mut data, 0x505, &curr);
        assert!((data.fccu_load_current - 15.50).abs() < 1e-2);
        assert!((data.fccu_ho_current_1 - 3.20).abs() < 1e-2);
        assert!((data.fccu_ho_current_2 - 4.10).abs() < 1e-2);
        assert!((data.fccu_ho_current_3 - (-1.50)).abs() < 1e-2);

        // MCU_ANALOG_PEDALS (0x103) & MCU_ANALOG_OUTPUTS (0x109)
        let mut ped = [0u8; 4];
        ped[0..2].copy_from_slice(&25000i16.to_le_bytes()); // 2.5 V
        ped[2..4].copy_from_slice(&12500i16.to_le_bytes()); // 1.25 V
        decode_can_frame(&parser, &mut data, 0x103, &ped);
        assert!((data.accel_pedal_voltage - 2.5).abs() < 1e-3);
        assert!((data.brake_pedal_voltage - 1.25).abs() < 1e-3);

        decode_can_frame(&parser, &mut data, 0x109, &ped);
        assert!((data.accel_output_voltage - 2.5).abs() < 1e-3);
        assert!((data.brake_output_voltage - 1.25).abs() < 1e-3);

        // MCU_FAULTS (0x101): EMERGENCY_SWITCH (bit 0) + ERROR_FC_V_LOW (bit 8)
        decode_can_frame(&parser, &mut data, 0x101, &[0x01, 0x01, 0, 0, 0, 0, 0, 0]);
        assert_eq!(data.mcu_active_faults, vec!["EMERGENCY_SWITCH", "ERROR_FC_V_LOW"]);

        // CCU_STATUS (0x10F): 1 = OPERATIONAL
        decode_can_frame(&parser, &mut data, 0x10F, &[1]);
        assert_eq!(data.ccu_status, 1);

        // SWU_STATUS (0x300): can_state=0, lap=3, lap_time_ms=65400, total_time_ms=195000
        let mut swu = [0u8; 8];
        swu[0] = 0;
        swu[1] = 3;
        swu[2..5].copy_from_slice(&65400u32.to_le_bytes()[0..3]);
        swu[5..8].copy_from_slice(&195000u32.to_le_bytes()[0..3]);
        decode_can_frame(&parser, &mut data, 0x300, &swu);
        assert_eq!(data.swu_can_state, 0);
        assert_eq!(data.lap_number, 3);
        assert_eq!(data.lap_time_ms, 65400);
        assert_eq!(data.total_time_ms, 195000);

        // LCU_STATUS (0x401): front OK (instance=0, fault=0), back FAULT (instance=1, fault=1)
        decode_can_frame(&parser, &mut data, 0x401, &[0b0000_0000]);
        assert!(!data.lcu_front_fault);
        decode_can_frame(&parser, &mut data, 0x401, &[0b0000_0011]);
        assert!(data.lcu_back_fault);

        // Unknown frame ID should leave data untouched
        let snapshot = data.clone();
        decode_can_frame(&parser, &mut data, 0x7FF, &[0xFF; 8]);
        assert_eq!(data, snapshot);
    }

    #[test]
    fn test_encode_fccu_commands() {
        assert_eq!(
            encode_fccu_command("system_enable", true).unwrap(),
            (0x510, "FCCU_SYSTEM_ENABLE", [0x01])
        );
        assert_eq!(
            encode_fccu_command("main_valve", false).unwrap(),
            (0x511, "FCCU_MAIN_VALVE_COMMAND", [0x00])
        );
        assert_eq!(
            encode_fccu_command("manual_purge", true).unwrap(),
            (0x512, "FCCU_MANUAL_PURGE", [0x01])
        );
        assert_eq!(
            encode_fccu_command("fan_on", false).unwrap(),
            (0x513, "FCCU_FAN", [0x00])
        );
        assert!(encode_fccu_command("invalid_cmd", true).is_err());

        // 2-byte FCCU_FAN with CMD_FAN_ON and CMD_FAN_DUTY (0..=100%)
        let (fan_id, fan_name, fan_payload) = encode_fccu_fan(true, 75);
        assert_eq!((fan_id, fan_name, fan_payload), (0x513, "FCCU_FAN", [0x01, 75]));

        let (_, _, clamped_payload) = encode_fccu_fan(true, 150);
        assert_eq!(clamped_payload, [0x01, 100]);

        let parser = create_dbc_parser();
        let mut buf = [0u8; 8];
        buf[..2].copy_from_slice(&fan_payload);
        let decoded = parser.decode_msg(fan_id | (1 << 31), &buf).expect("FCCU_FAN in DBC");
        assert_eq!(decoded.signals["CMD_FAN_ON"].value.physical, 1.0);
        assert_eq!(decoded.signals["CMD_FAN_DUTY"].value.physical, 75.0);
    }

    #[test]
    fn test_encode_fccu_settings() {
        let (fan_data, valve_data) = encode_fccu_settings(2, 300, 1000, 500, 255);
        assert_eq!(fan_data[0], 2);
        assert_eq!(fan_data[1], 0);
        assert_eq!(u16::from_le_bytes([fan_data[2], fan_data[3]]), 1000);
        assert_eq!(u16::from_le_bytes([fan_data[4], fan_data[5]]), 500);
        assert_eq!(u16::from_le_bytes([fan_data[6], fan_data[7]]), 255);

        assert_eq!(u16::from_le_bytes([valve_data[0], valve_data[1]]), 300);
        assert_eq!(u16::from_le_bytes([valve_data[2], valve_data[3]]), 100);

        // Fan mode masked to 2 bits
        let (masked_fan, _) = encode_fccu_settings(0xFF, 10, 0, 0, 0);
        assert_eq!(masked_fan[0], 0x03);
    }

    #[test]
    fn test_encode_lighting_bitmask() {
        assert_eq!(encode_lighting(false, false, false, false, false, false), 0x00);
        assert_eq!(encode_lighting(true, false, false, false, false, false), 0b0000_0001);
        assert_eq!(encode_lighting(false, true, false, true, false, true), 0b0010_1010);
        assert_eq!(encode_lighting(true, true, true, true, true, true), 0b0011_1111);
    }

    #[test]
    fn test_parse_pcan_channel() {
        assert_eq!(parse_pcan_channel("1"), Some(0x51));
        assert_eq!(parse_pcan_channel("2"), Some(0x52));
        assert_eq!(parse_pcan_channel("0x53"), Some(0x53));
        assert_eq!(parse_pcan_channel("0X58"), Some(0x58));
        assert_eq!(parse_pcan_channel("81"), Some(0x51));
        assert_eq!(parse_pcan_channel("0"), None);
        assert_eq!(parse_pcan_channel("invalid"), None);
    }

    #[test]
    fn test_validate_db_config() {
        let valid = DbConfig::default();
        assert!(validate_db_config(&valid).is_ok());

        let empty_host = DbConfig { host: "   ".into(), ..valid.clone() };
        assert!(validate_db_config(&empty_host).is_err());

        let zero_port = DbConfig { port: 0, ..valid.clone() };
        assert!(validate_db_config(&zero_port).is_err());

        let empty_db = DbConfig { dbname: "".into(), ..valid.clone() };
        assert!(validate_db_config(&empty_db).is_err());

        let empty_user = DbConfig { user: "".into(), ..valid };
        assert!(validate_db_config(&empty_user).is_err());
    }

    #[test]
    fn test_system_enable_cyclic_flag_lifecycle() {
        let can_state = CanState::new(
            Arc::new(RwLock::new(None)),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(!can_state.system_enable_cyclic.load(Ordering::SeqCst));

        // Enabling without adapter fails and must not arm cyclic TX
        assert!(execute_fccu_command("system_enable", true, &can_state).is_err());
        assert!(!can_state.system_enable_cyclic.load(Ordering::SeqCst));

        // Disabling always clears cyclic TX immediately even if adapter is gone
        can_state.system_enable_cyclic.store(true, Ordering::SeqCst);
        assert!(execute_fccu_command("system_enable", false, &can_state).is_err());
        assert!(!can_state.system_enable_cyclic.load(Ordering::SeqCst));
    }
}
