use crate::{CanReadData, EngineData};
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CSV_HEADER: &str = "timestamp_ms,timestamp_iso,source,u_fc,u_sc,u_mc,i_fc,i_sc,i_mc,p_fc,p_sc,p_mc,temperature,rpm,speed,h2_flow,h2_total_volume,h2_lp_pressure,h2_hp_pressure,energy_wh";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RecordingStatus {
    pub recording: bool,
    pub save_dir: String,
    pub current_file: Option<String>,
    pub current_filename: Option<String>,
    pub source: Option<String>,
    pub sample_count: u64,
    pub started_at_ms: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RideSummary {
    pub filename: String,
    pub file_path: String,
    pub source: String,
    pub started_at_iso: String,
    pub started_at_ms: u64,
    pub duration_ms: u64,
    pub sample_count: u64,
    pub file_size_bytes: u64,
    pub max_power_fc: f64,
    pub avg_power_fc: f64,
    pub max_rpm: f64,
    pub max_speed: f64,
    pub max_temp: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RidePoint {
    pub t_ms: u64,
    pub t_iso: String,
    pub u_fc: f64,
    pub u_sc: f64,
    pub u_mc: f64,
    pub i_fc: f64,
    pub i_sc: f64,
    pub i_mc: f64,
    pub p_fc: f64,
    pub p_sc: f64,
    pub p_mc: f64,
    pub temperature: f64,
    pub rpm: f64,
    pub speed: f64,
    pub h2_flow: f64,
    pub h2_total_volume: f64,
    pub h2_lp_pressure: f64,
    pub h2_hp_pressure: f64,
    pub energy_wh: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RideStats {
    pub duration_ms: u64,
    pub total_samples: u64,
    pub returned_samples: u64,
    pub avg_u_fc: f64,
    pub max_u_fc: f64,
    pub avg_i_fc: f64,
    pub max_i_fc: f64,
    pub avg_p_fc: f64,
    pub max_p_fc: f64,
    pub max_temp: f64,
    pub avg_temp: f64,
    pub max_rpm: f64,
    pub max_speed: f64,
    pub avg_h2_flow: f64,
    pub max_h2_flow: f64,
    pub max_h2_total_volume: f64,
    pub max_energy_wh: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RideData {
    pub filename: String,
    pub file_path: String,
    pub source: String,
    pub stats: RideStats,
    pub points: Vec<RidePoint>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct RecorderConfig {
    save_dir: String,
}

#[derive(Clone, Copy)]
struct BufferedSample {
    t_ms: u64,
    u_fc: f64,
    u_sc: f64,
    u_mc: f64,
    i_fc: f64,
    i_sc: f64,
    i_mc: f64,
    p_fc: f64,
    p_sc: f64,
    p_mc: f64,
    temperature: f64,
    rpm: f64,
    speed: f64,
    h2_flow: f64,
    h2_total_volume: f64,
    h2_lp_pressure: f64,
    h2_hp_pressure: f64,
    energy_wh: f64,
}

fn format_ms_to_local_iso(t_ms: u64) -> String {
    let secs = (t_ms / 1000) as i64;
    let nanos = ((t_ms % 1000) * 1_000_000) as u32;
    match Local.timestamp_opt(secs, nanos).single() {
        Some(dt) => dt.format("%Y-%m-%dT%H:%M:%S%.3f").to_string(),
        None => {
            let dt: DateTime<Local> = SystemTime::now().into();
            dt.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()
        }
    }
}

struct ActiveSession {
    save_dir: PathBuf,
    file_path: PathBuf,
    filename: String,
    source: String,
    started_at_ms: u64,
    buffer: Vec<BufferedSample>,
}

impl ActiveSession {
    fn flush_to_disk(&self) -> Result<PathBuf, String> {
        fs::create_dir_all(&self.save_dir).map_err(|e| {
            format!(
                "Nie udało się utworzyć folderu '{}': {}",
                self.save_dir.display(),
                e
            )
        })?;

        let final_path = if self.file_path.exists() {
            let date_str = Local::now().format("%Y-%m-%d").to_string();
            next_versioned_csv_path(&self.save_dir, &date_str)
        } else {
            self.file_path.clone()
        };

        let file = File::create(&final_path).map_err(|e| {
            format!(
                "Nie udało się utworzyć pliku '{}': {}",
                final_path.display(),
                e
            )
        })?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writeln!(writer, "{}", CSV_HEADER)
            .map_err(|e| format!("Błąd zapisu nagłówka CSV: {}", e))?;

        for s in &self.buffer {
            let t_iso = format_ms_to_local_iso(s.t_ms);
            writeln!(
                writer,
                "{},{},{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.3},{:.2},{:.2},{:.4},{:.4},{:.3},{:.3},{:.4}",
                s.t_ms,
                t_iso,
                self.source,
                s.u_fc,
                s.u_sc,
                s.u_mc,
                s.i_fc,
                s.i_sc,
                s.i_mc,
                s.p_fc,
                s.p_sc,
                s.p_mc,
                s.temperature,
                s.rpm,
                s.speed,
                s.h2_flow,
                s.h2_total_volume,
                s.h2_lp_pressure,
                s.h2_hp_pressure,
                s.energy_wh
            )
            .map_err(|e| format!("Błąd zapisu wiersza CSV: {}", e))?;
        }

        writer
            .flush()
            .map_err(|e| format!("Błąd zapisu końcowego pliku CSV: {}", e))?;

        Ok(final_path)
    }
}

struct RecorderInner {
    save_dir: PathBuf,
    config_path: Option<PathBuf>,
    session: Option<ActiveSession>,
}

impl Drop for RecorderInner {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            if !session.buffer.is_empty() {
                let _ = session.flush_to_disk();
            }
        }
    }
}

#[derive(Clone)]
pub struct RecorderState {
    inner: Arc<Mutex<RecorderInner>>,
    is_recording: Arc<AtomicBool>,
    sample_count: Arc<AtomicU64>,
}

/// Resolves the default telemetry recording directory (`<User Documents>/engine-diag`).
pub fn resolve_default_save_dir(document_dir: Option<PathBuf>) -> PathBuf {
    if let Some(docs) = document_dir {
        return docs.join("engine-diag");
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile).join("Documents").join("engine-diag");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join("Documents").join("engine-diag");
        }
    }
    PathBuf::from("engine-diag")
}

/// Computes the next available versioned CSV filename `YYYY-MM-DD-v<N>.csv` in `dir`.
pub fn next_versioned_csv_path(dir: &Path, date_str: &str) -> PathBuf {
    let prefix = format!("{}-v", date_str);
    let mut max_version: u32 = 0;

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if let Some(rest) = name_str.strip_prefix(&prefix) {
                if let Some(num_str) = rest.strip_suffix(".csv") {
                    if let Ok(v) = num_str.parse::<u32>() {
                        if v > max_version {
                            max_version = v;
                        }
                    }
                }
            }
        }
    }

    dir.join(format!("{}-v{}.csv", date_str, max_version + 1))
}

fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn load_persisted_save_dir(config_path: &Path) -> Option<PathBuf> {
    let content = fs::read_to_string(config_path).ok()?;
    let cfg: RecorderConfig = serde_json::from_str(&content).ok()?;
    let trimmed = cfg.save_dir.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn save_persisted_save_dir(config_path: &Path, save_dir: &Path) {
    if let Some(parent) = config_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let cfg = RecorderConfig {
        save_dir: save_dir.to_string_lossy().to_string(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&cfg) {
        let _ = fs::write(config_path, json);
    }
}

impl RecorderState {
    pub fn new(default_save_dir: PathBuf, config_path: Option<PathBuf>) -> Self {
        let save_dir = config_path
            .as_deref()
            .and_then(load_persisted_save_dir)
            .unwrap_or(default_save_dir);

        Self {
            inner: Arc::new(Mutex::new(RecorderInner {
                save_dir,
                config_path,
                session: None,
            })),
            is_recording: Arc::new(AtomicBool::new(false)),
            sample_count: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Lock-free read of the current buffered sample count.
    pub fn sample_count(&self) -> u64 {
        self.sample_count.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> RecordingStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::build_status(&guard)
    }

    fn build_status(inner: &RecorderInner) -> RecordingStatus {
        match &inner.session {
            Some(s) => RecordingStatus {
                recording: true,
                save_dir: inner.save_dir.to_string_lossy().to_string(),
                current_file: Some(s.file_path.to_string_lossy().to_string()),
                current_filename: Some(s.filename.clone()),
                source: Some(s.source.clone()),
                sample_count: s.buffer.len() as u64,
                started_at_ms: Some(s.started_at_ms),
            },
            None => RecordingStatus {
                recording: false,
                save_dir: inner.save_dir.to_string_lossy().to_string(),
                current_file: None,
                current_filename: None,
                source: None,
                sample_count: 0,
                started_at_ms: None,
            },
        }
    }

    pub fn set_save_dir(&self, new_dir: String) -> Result<RecordingStatus, String> {
        let trimmed = new_dir.trim();
        if trimmed.is_empty() {
            return Err("Ścieżka zapisu nie może być pusta".to_string());
        }
        let path = PathBuf::from(trimmed);
        fs::create_dir_all(&path)
            .map_err(|e| format!("Nie udało się utworzyć katalogu '{}': {}", trimmed, e))?;

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.session.is_some() {
            return Err("Zatrzymaj nagrywanie przed zmianą folderu zapisu".to_string());
        }
        guard.save_dir = path.clone();
        if let Some(cfg_path) = &guard.config_path {
            save_persisted_save_dir(cfg_path, &path);
        }
        Ok(Self::build_status(&guard))
    }

    pub fn start_recording(&self, source: &str) -> Result<RecordingStatus, String> {
        let normalized_source = match source.trim().to_lowercase().as_str() {
            "can" => "can".to_string(),
            "grafana" | "db" | "postgres" => "grafana".to_string(),
            other => {
                return Err(format!("Nieobsługiwane źródło nagrywania: {}", other));
            }
        };

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.session.is_some() {
            return Ok(Self::build_status(&guard));
        }

        fs::create_dir_all(&guard.save_dir).map_err(|e| {
            format!(
                "Nie udało się utworzyć folderu '{}': {}",
                guard.save_dir.display(),
                e
            )
        })?;

        let date_str = Local::now().format("%Y-%m-%d").to_string();
        let file_path = next_versioned_csv_path(&guard.save_dir, &date_str);
        let filename = file_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| format!("{}-v1.csv", date_str));

        let started_at_ms = current_timestamp_ms();

        guard.session = Some(ActiveSession {
            save_dir: guard.save_dir.clone(),
            file_path,
            filename,
            source: normalized_source,
            started_at_ms,
            buffer: Vec::with_capacity(4096),
        });
        self.sample_count.store(0, Ordering::Relaxed);
        self.is_recording.store(true, Ordering::Release);

        Ok(Self::build_status(&guard))
    }

    /// Stops recording and writes all buffered samples from RAM to the target `.csv` file in one batch.
    pub fn stop_recording(&self) -> Result<RecordingStatus, String> {
        self.is_recording.store(false, Ordering::Release);
        let (session_opt, stopped_status) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let session = guard.session.take();
            self.sample_count.store(0, Ordering::Relaxed);
            let status = Self::build_status(&guard);
            (session, status)
        };

        if let Some(session) = session_opt {
            session.flush_to_disk()?;
        }

        Ok(stopped_status)
    }

    /// Appends a CAN telemetry snapshot into the in-memory buffer if recording is active for `"can"`.
    /// Zero heap allocations and zero disk I/O occur here; CSV formatting & writing happen on `stop_recording`.
    pub fn record_can_sample(&self, data: &CanReadData) {
        if !self.is_recording.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = guard.session.as_mut() else {
            return;
        };
        if session.source != "can" {
            return;
        }

        let t_ms = current_timestamp_ms();
        let p_sc = data.sc_voltage * data.sc_current;
        let p_mc = data.mc_supply_voltage * data.mc_supply_current;
        let h2_hp = if data.h2_hp_pressure != 0.0 {
            data.h2_hp_pressure
        } else {
            data.h2_high_pressure
        };

        session.buffer.push(BufferedSample {
            t_ms,
            u_fc: data.fc_output_voltage,
            u_sc: data.sc_voltage,
            u_mc: data.mc_supply_voltage,
            i_fc: data.fc_output_current,
            i_sc: data.sc_current,
            i_mc: data.mc_supply_current,
            p_fc: data.fc_w,
            p_sc,
            p_mc,
            temperature: data.fc_temp,
            rpm: data.rpm,
            speed: data.speed,
            h2_flow: data.h2_flow,
            h2_total_volume: data.h2_total_volume,
            h2_lp_pressure: data.h2_lp_pressure,
            h2_hp_pressure: h2_hp,
            energy_wh: data.energy_wh,
        });
        self.sample_count
            .store(session.buffer.len() as u64, Ordering::Relaxed);
    }

    /// Appends a Grafana (PostgreSQL) telemetry snapshot into the in-memory buffer if recording is active for `"grafana"`.
    /// Zero heap allocations and zero disk I/O occur here; CSV formatting & writing happen on `stop_recording`.
    pub fn record_grafana_sample(&self, data: &EngineData) {
        if !self.is_recording.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = guard.session.as_mut() else {
            return;
        };
        if session.source != "grafana" {
            return;
        }

        let t_ms = current_timestamp_ms();
        session.buffer.push(BufferedSample {
            t_ms,
            u_fc: data.voltage1,
            u_sc: data.voltage2,
            u_mc: data.voltage3,
            i_fc: data.current1,
            i_sc: data.current2,
            i_mc: data.current3,
            p_fc: data.power1,
            p_sc: data.power2,
            p_mc: data.power3,
            temperature: data.temperature,
            rpm: data.rpm,
            speed: 0.0,
            h2_flow: 0.0,
            h2_total_volume: 0.0,
            h2_lp_pressure: 0.0,
            h2_hp_pressure: 0.0,
            energy_wh: 0.0,
        });
        self.sample_count
            .store(session.buffer.len() as u64, Ordering::Relaxed);
    }

    pub fn save_dir_path(&self) -> PathBuf {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.save_dir.clone()
    }

    pub fn list_rides(&self) -> Result<Vec<RideSummary>, String> {
        let dir = self.save_dir_path();
        list_rides_in_dir(&dir)
    }

    pub fn delete_ride(&self, file_path: &str) -> Result<(), String> {
        let dir = self.save_dir_path();
        let target = PathBuf::from(file_path);

        // Prevent deleting the file currently being recorded
        {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(session) = &guard.session {
                if session.file_path == target {
                    return Err("Nie można usunąć pliku, który jest aktualnie nagrywany".to_string());
                }
            }
        }

        let canon_dir = fs::canonicalize(&dir)
            .map_err(|e| format!("Folder zapisu nie istnieje: {}", e))?;
        let canon_target = fs::canonicalize(&target)
            .map_err(|e| format!("Plik nie istnieje: {}", e))?;

        if !canon_target.starts_with(&canon_dir) {
            return Err("Można usuwać wyłącznie pliki z wybranego folderu zapisu".to_string());
        }
        if canon_target.extension().and_then(|e| e.to_str()) != Some("csv") {
            return Err("Można usuwać wyłącznie pliki .csv".to_string());
        }

        fs::remove_file(&canon_target)
            .map_err(|e| format!("Nie udało się usunąć pliku: {}", e))
    }
}

fn parse_csv_row(line: &str) -> Option<(String, RidePoint)> {
    let cols: Vec<&str> = line.split(',').collect();
    if cols.len() < 14 {
        return None;
    }
    let get_f64 = |idx: usize| -> f64 {
        cols.get(idx)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    };

    let t_ms = cols[0].trim().parse::<u64>().ok()?;
    let t_iso = cols[1].trim().to_string();
    let source = cols[2].trim().to_string();

    let point = RidePoint {
        t_ms,
        t_iso,
        u_fc: get_f64(3),
        u_sc: get_f64(4),
        u_mc: get_f64(5),
        i_fc: get_f64(6),
        i_sc: get_f64(7),
        i_mc: get_f64(8),
        p_fc: get_f64(9),
        p_sc: get_f64(10),
        p_mc: get_f64(11),
        temperature: get_f64(12),
        rpm: get_f64(13),
        speed: get_f64(14),
        h2_flow: get_f64(15),
        h2_total_volume: get_f64(16),
        h2_lp_pressure: get_f64(17),
        h2_hp_pressure: get_f64(18),
        energy_wh: get_f64(19),
    };

    Some((source, point))
}

/// Summarizes a single CSV ride file without holding all points or allocating per line.
pub fn summarize_ride_file(path: &Path) -> Result<RideSummary, String> {
    let meta = fs::metadata(path).map_err(|e| format!("Błąd odczytu metadanych: {}", e))?;
    let file_size_bytes = meta.len();
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    let file = File::open(path).map_err(|e| format!("Błąd otwarcia pliku: {}", e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line_buf = String::with_capacity(256);

    let mut source = "can".to_string();
    let mut started_at_iso = String::new();
    let mut started_at_ms: u64 = 0;
    let mut last_ms: u64 = 0;
    let mut sample_count: u64 = 0;
    let mut sum_p_fc: f64 = 0.0;
    let mut max_power_fc: f64 = 0.0;
    let mut max_rpm: f64 = 0.0;
    let mut max_speed: f64 = 0.0;
    let mut max_temp: f64 = 0.0;

    let mut line_idx = 0usize;
    loop {
        line_buf.clear();
        let bytes = match reader.read_line(&mut line_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => continue,
        };
        if bytes == 0 {
            break;
        }
        let line = line_buf.trim();
        let current_idx = line_idx;
        line_idx += 1;

        if current_idx == 0 && line.starts_with("timestamp_ms") {
            continue;
        }
        if line.is_empty() {
            continue;
        }

        let mut cols = line.split(',');
        let Some(t_ms) = cols.next().and_then(|s| s.trim().parse::<u64>().ok()) else {
            continue;
        };
        let Some(iso_col) = cols.next() else {
            continue;
        };
        let Some(src_col) = cols.next() else {
            continue;
        };

        // Columns 3..8 are u_fc..i_mc (skip 6 columns to reach col 9 = p_fc)
        let Some(p_fc_col) = cols.nth(6) else {
            continue;
        };
        let p_fc = p_fc_col
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        // Skip col 10 (p_sc), col 11 (p_mc) -> col 12 (temperature)
        let temp = cols
            .nth(2)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        // Col 13 (rpm)
        let rpm = cols
            .next()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        // Col 14 (speed, optional)
        let speed = cols
            .next()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);

        if sample_count == 0 {
            source = src_col.trim().to_string();
            started_at_iso = iso_col.trim().to_string();
            started_at_ms = t_ms;
        }
        last_ms = t_ms;
        sample_count += 1;
        sum_p_fc += p_fc;
        if p_fc > max_power_fc {
            max_power_fc = p_fc;
        }
        if rpm > max_rpm {
            max_rpm = rpm;
        }
        if speed > max_speed {
            max_speed = speed;
        }
        if temp > max_temp {
            max_temp = temp;
        }
    }

    let duration_ms = last_ms.saturating_sub(started_at_ms);
    let avg_power_fc = if sample_count > 0 {
        sum_p_fc / sample_count as f64
    } else {
        0.0
    };

    Ok(RideSummary {
        filename,
        file_path: path.to_string_lossy().to_string(),
        source,
        started_at_iso,
        started_at_ms,
        duration_ms,
        sample_count,
        file_size_bytes,
        max_power_fc,
        avg_power_fc,
        max_rpm,
        max_speed,
        max_temp,
    })
}

/// Lists all `.csv` ride files in `dir`, sorted newest first.
pub fn list_rides_in_dir(dir: &Path) -> Result<Vec<RideSummary>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let entries = fs::read_dir(dir)
        .map_err(|e| format!("Nie udało się odczytać folderu '{}': {}", dir.display(), e))?;

    let mut rides = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        {
            if let Ok(summary) = summarize_ride_file(&path) {
                rides.push(summary);
            }
        }
    }

    // Sort newest first by started_at_ms, falling back to filename descending
    rides.sort_by(|a, b| {
        b.started_at_ms
            .cmp(&a.started_at_ms)
            .then_with(|| b.filename.cmp(&a.filename))
    });

    Ok(rides)
}

/// Loads a CSV ride file, computing exact summary statistics over all rows
/// and downsampling `points` to at most `max_points` for responsive plotting.
pub fn load_ride_from_path(path: &Path, max_points: usize) -> Result<RideData, String> {
    if path.extension().and_then(|e| e.to_str()).map(|s| s.to_lowercase()) != Some("csv".to_string()) {
        return Err("Wybrany plik nie jest plikiem CSV".to_string());
    }
    let file = File::open(path)
        .map_err(|e| format!("Nie udało się otworzyć pliku '{}': {}", path.display(), e))?;
    let reader = BufReader::new(file);

    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut source = "can".to_string();
    let mut all_points: Vec<RidePoint> = Vec::new();

    let mut sum_u_fc = 0.0;
    let mut max_u_fc = 0.0_f64;
    let mut sum_i_fc = 0.0;
    let mut max_i_fc = 0.0_f64;
    let mut sum_p_fc = 0.0;
    let mut max_p_fc = 0.0_f64;
    let mut sum_temp = 0.0;
    let mut max_temp = 0.0_f64;
    let mut max_rpm = 0.0_f64;
    let mut max_speed = 0.0_f64;
    let mut sum_h2_flow = 0.0;
    let mut max_h2_flow = 0.0_f64;
    let mut max_h2_total_volume = 0.0_f64;
    let mut max_energy_wh = 0.0_f64;

    for (idx, line_res) in reader.lines().enumerate() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => continue,
        };
        if idx == 0 && line.starts_with("timestamp_ms") {
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Some((row_source, pt)) = parse_csv_row(&line) {
            if all_points.is_empty() {
                source = row_source;
            }
            sum_u_fc += pt.u_fc;
            max_u_fc = max_u_fc.max(pt.u_fc);
            sum_i_fc += pt.i_fc;
            max_i_fc = max_i_fc.max(pt.i_fc);
            sum_p_fc += pt.p_fc;
            max_p_fc = max_p_fc.max(pt.p_fc);
            sum_temp += pt.temperature;
            max_temp = max_temp.max(pt.temperature);
            max_rpm = max_rpm.max(pt.rpm);
            max_speed = max_speed.max(pt.speed);
            sum_h2_flow += pt.h2_flow;
            max_h2_flow = max_h2_flow.max(pt.h2_flow);
            max_h2_total_volume = max_h2_total_volume.max(pt.h2_total_volume);
            max_energy_wh = max_energy_wh.max(pt.energy_wh);
            all_points.push(pt);
        }
    }

    let total_samples = all_points.len() as u64;
    let duration_ms = match (all_points.first(), all_points.last()) {
        (Some(first), Some(last)) => last.t_ms.saturating_sub(first.t_ms),
        _ => 0,
    };

    let denom = if total_samples > 0 {
        total_samples as f64
    } else {
        1.0
    };

    let limit = max_points.max(2);
    let points = if all_points.len() <= limit {
        all_points
    } else {
        let mut sampled = Vec::with_capacity(limit);
        let last_idx = all_points.len() - 1;
        for i in 0..limit {
            let idx = (i * last_idx) / (limit - 1);
            sampled.push(all_points[idx].clone());
        }
        sampled
    };

    let stats = RideStats {
        duration_ms,
        total_samples,
        returned_samples: points.len() as u64,
        avg_u_fc: if total_samples > 0 { sum_u_fc / denom } else { 0.0 },
        max_u_fc,
        avg_i_fc: if total_samples > 0 { sum_i_fc / denom } else { 0.0 },
        max_i_fc,
        avg_p_fc: if total_samples > 0 { sum_p_fc / denom } else { 0.0 },
        max_p_fc,
        max_temp,
        avg_temp: if total_samples > 0 { sum_temp / denom } else { 0.0 },
        max_rpm,
        max_speed,
        avg_h2_flow: if total_samples > 0 { sum_h2_flow / denom } else { 0.0 },
        max_h2_flow,
        max_h2_total_volume,
        max_energy_wh,
    };

    Ok(RideData {
        filename,
        file_path: path.to_string_lossy().to_string(),
        source,
        stats,
        points,
    })
}

/// Opens a native OS folder selection dialog without extra crate dependencies.
pub fn pick_folder_native(initial_dir: Option<&Path>) -> Result<Option<String>, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let init_escaped = initial_dir
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().replace('\'', "''"))
            .unwrap_or_default();

        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
             Add-Type -AssemblyName System.Windows.Forms; \
             $dlg = New-Object System.Windows.Forms.FolderBrowserDialog; \
             $dlg.Description = 'Wybierz folder zapisu plików CSV (engine-diag)'; \
             $dlg.ShowNewFolderButton = $true; \
             if ('{init}' -ne '') {{ $dlg.SelectedPath = '{init}' }}; \
             $res = $dlg.ShowDialog(); \
             if ($res -eq [System.Windows.Forms.DialogResult]::OK) {{ Write-Output $dlg.SelectedPath }}",
            init = init_escaped
        );

        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Nie udało się otworzyć okna wyboru folderu: {}", e))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("Błąd okna wyboru folderu: {}", stderr.trim()));
        }

        let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if selected.is_empty() {
            Ok(None)
        } else {
            Ok(Some(selected))
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = initial_dir;
        let output = std::process::Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose folder with prompt \"Wybierz folder zapisu plików CSV\")",
            ])
            .output()
            .map_err(|e| format!("Nie udało się otworzyć okna wyboru folderu: {}", e))?;

        if !output.status.success() {
            return Ok(None);
        }
        let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if selected.is_empty() {
            Ok(None)
        } else {
            Ok(Some(selected))
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = initial_dir;
        let output = std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Wybierz folder zapisu plików CSV",
            ])
            .output()
            .map_err(|e| format!("Nie udało się otworzyć okna wyboru folderu (zenity): {}", e))?;

        if !output.status.success() {
            return Ok(None);
        }
        let selected = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if selected.is_empty() {
            Ok(None)
        } else {
            Ok(Some(selected))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn temp_test_dir(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("engine_diag_test_{}_{}", name, nonce));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_next_versioned_csv_path_increments_cleanly() {
        let dir = temp_test_dir("versioning");

        let p1 = next_versioned_csv_path(&dir, "2026-12-08");
        assert_eq!(p1.file_name().unwrap().to_string_lossy(), "2026-12-08-v1.csv");

        fs::write(&p1, CSV_HEADER).unwrap();
        let p2 = next_versioned_csv_path(&dir, "2026-12-08");
        assert_eq!(p2.file_name().unwrap().to_string_lossy(), "2026-12-08-v2.csv");

        // Gap in versions (e.g. v5 exists) -> next should be v6
        fs::write(dir.join("2026-12-08-v5.csv"), CSV_HEADER).unwrap();
        let p6 = next_versioned_csv_path(&dir, "2026-12-08");
        assert_eq!(p6.file_name().unwrap().to_string_lossy(), "2026-12-08-v6.csv");

        // Different date starts at v1
        let other = next_versioned_csv_path(&dir, "2026-12-09");
        assert_eq!(other.file_name().unwrap().to_string_lossy(), "2026-12-09-v1.csv");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_record_can_and_load_ride_roundtrip() {
        let dir = temp_test_dir("roundtrip");
        let cfg_path = dir.join("config.json");
        let recorder = RecorderState::new(dir.clone(), Some(cfg_path));

        let status = recorder.start_recording("can").unwrap();
        assert!(status.recording);
        assert_eq!(status.source.as_deref(), Some("can"));
        let csv_file = status.current_file.clone().unwrap();

        let mut sample = CanReadData::default();
        sample.fc_output_voltage = 48.5;
        sample.fc_output_current = 12.0;
        sample.fc_w = 582.0;
        sample.fc_temp = 54.2;
        sample.rpm = 3100.0;
        sample.speed = 38.4;
        sample.h2_flow = 8.5;
        sample.h2_total_volume = 120.0;
        sample.h2_lp_pressure = 1.6;
        sample.h2_hp_pressure = 280.0;
        sample.energy_wh = 45.2;

        recorder.record_can_sample(&sample);
        std::thread::sleep(Duration::from_millis(5));
        sample.fc_output_voltage = 47.5;
        sample.fc_w = 600.0;
        recorder.record_can_sample(&sample);

        // Grafana sample must be ignored while recording CAN
        let pg_data = EngineData::default();
        recorder.record_grafana_sample(&pg_data);
        assert_eq!(recorder.sample_count(), 2);

        // While recording is active, samples stay in the RAM buffer (no file written to disk yet)
        assert!(
            !Path::new(&csv_file).exists(),
            "CSV file should not be written to disk until recording stops"
        );
        assert_eq!(recorder.status().sample_count, 2);

        let stopped = recorder.stop_recording().unwrap();
        assert!(!stopped.recording);
        assert!(
            Path::new(&csv_file).exists(),
            "CSV file should be flushed from buffer to disk on stop"
        );

        let rides = recorder.list_rides().unwrap();
        assert_eq!(rides.len(), 1);
        assert_eq!(rides[0].sample_count, 2);
        assert_eq!(rides[0].source, "can");
        assert!((rides[0].max_power_fc - 600.0).abs() < 1e-2);

        let loaded = load_ride_from_path(Path::new(&csv_file), 100).unwrap();
        assert_eq!(loaded.points.len(), 2);
        assert_eq!(loaded.stats.total_samples, 2);
        assert!((loaded.stats.avg_u_fc - 48.0).abs() < 1e-2);
        assert!((loaded.stats.max_p_fc - 600.0).abs() < 1e-2);
        assert!((loaded.stats.max_h2_flow - 8.5).abs() < 1e-2);

        // Delete ride
        recorder.delete_ride(&csv_file).unwrap();
        assert!(recorder.list_rides().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_downsampling_preserves_endpoints_and_exact_stats() {
        let dir = temp_test_dir("downsample");
        let csv_path = dir.join("2026-12-08-v1.csv");
        let mut content = format!("{}\n", CSV_HEADER);
        for i in 0..100u64 {
            let p = (i as f64) * 10.0;
            content.push_str(&format!(
                "{},2026-12-08T12:00:00.000,grafana,48.0,24.0,30.0,10.0,5.0,5.0,{:.2},0,0,50.0,2000,0,0,0,0,0,0\n",
                1_700_000_000_000 + i * 100,
                p
            ));
        }
        fs::write(&csv_path, content).unwrap();

        let loaded = load_ride_from_path(&csv_path, 20).unwrap();
        assert_eq!(loaded.stats.total_samples, 100);
        assert_eq!(loaded.stats.returned_samples, 20);
        assert_eq!(loaded.points.len(), 20);
        assert_eq!(loaded.points.first().unwrap().p_fc, 0.0);
        assert_eq!(loaded.points.last().unwrap().p_fc, 990.0);
        assert!((loaded.stats.max_p_fc - 990.0).abs() < 1e-2);
        assert_eq!(loaded.stats.duration_ms, 9900);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_set_save_dir_persists_to_config() {
        let base = temp_test_dir("persist");
        let cfg = base.join("recorder.json");
        let custom_dir = base.join("custom_logs");

        let rec1 = RecorderState::new(base.clone(), Some(cfg.clone()));
        let status = rec1
            .set_save_dir(custom_dir.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(status.save_dir, custom_dir.to_string_lossy());
        assert!(custom_dir.exists());

        // New RecorderState with same config file should restore custom_dir
        let rec2 = RecorderState::new(base.clone(), Some(cfg));
        assert_eq!(rec2.status().save_dir, custom_dir.to_string_lossy());

        let _ = fs::remove_dir_all(&base);
    }
}
