use engine_diag_lib::{
    apply_db_config, create_dbc_parser, decode_can_frame, disconnect_db_state,
    execute_fccu_command, execute_fccu_settings, execute_lighting, format_pcan_channel_label,
    load_persisted_db_config, migrate_legacy_db_config_state, read_can_connection_info,
    read_can_status, reconnect_db_state, should_use_tls, CanReadData, CanState, CredentialStore,
    DbConfig, DbConfigState, DbStatus, DbTlsMode, EngineData, LegacyDbConfigInput,
    MemoryCredentialStore, SaveDbConfigInput,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

#[test]
fn integration_db_config_persistence_and_watch_channel() {
    let temp_dir = std::env::temp_dir().join(format!(
        "engine_diag_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let cfg_path = temp_dir.join("db_config.json");

    let cred_store = Arc::new(MemoryCredentialStore::default());
    let (config_tx, mut config_rx) = tokio::sync::watch::channel(DbConfig::default());
    let db_status = Arc::new(RwLock::new(DbStatus {
        connected: false,
        message: "Inicjalizacja...".to_string(),
    }));
    let db_state = DbConfigState {
        tx: config_tx,
        status: db_status.clone(),
        manual_disconnected: Arc::new(AtomicBool::new(false)),
        config_path: cfg_path.clone(),
        cred_store: cred_store.clone(),
    };

    let updated = SaveDbConfigInput {
        host: "192.168.10.20".to_string(),
        port: 5433,
        user: "telemetry".to_string(),
        password: Some("secret_password".to_string()),
        clear_password: false,
        dbname: "hydrive_db".to_string(),
        tls_mode: DbTlsMode::Auto,
    };

    let msg = apply_db_config(updated, &db_state)
        .expect("apply_db_config should succeed for valid config");
    assert!(msg.contains("Dane zapisane pomyślnie"));

    // 1. Verify watch channel propagated the new config immediately to stream listener
    assert!(config_rx.has_changed().unwrap());
    let received = config_rx.borrow_and_update().clone();
    assert_eq!(received.host, "192.168.10.20");
    assert_eq!(received.port, 5433);
    assert_eq!(received.user, "telemetry");
    assert_eq!(received.password, "secret_password");
    assert_eq!(received.dbname, "hydrive_db");
    assert_eq!(received.tls_mode, DbTlsMode::Auto);
    assert!(should_use_tls(&received), "Remote host must use TLS");

    // 2. Verify single JSON config file on disk contains ONLY non-secret fields
    let raw_json = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!raw_json.contains("secret_password"));
    assert!(!raw_json.contains("password"));
    let reloaded = load_persisted_db_config(&cfg_path).expect("config file must exist");
    assert_eq!(reloaded.host, "192.168.10.20");
    assert_eq!(reloaded.port, 5433);
    assert_eq!(reloaded.user, "telemetry");
    assert_eq!(reloaded.dbname, "hydrive_db");
    assert_eq!(reloaded.tls_mode, DbTlsMode::Auto);

    // 3. Verify password was stored in the OS credential store
    assert_eq!(
        cred_store.get_password().unwrap().as_deref(),
        Some("secret_password")
    );

    // 4. Saving with empty password preserves existing secret in credential store
    let keep_pw = SaveDbConfigInput {
        host: "192.168.10.21".to_string(),
        port: 5433,
        user: "telemetry".to_string(),
        password: None,
        clear_password: false,
        dbname: "hydrive_db".to_string(),
        tls_mode: DbTlsMode::Require,
    };
    apply_db_config(keep_pw, &db_state).unwrap();
    let received2 = config_rx.borrow_and_update().clone();
    assert_eq!(received2.host, "192.168.10.21");
    assert_eq!(received2.password, "secret_password");

    // 5. Verify validation error (empty host or TLS disabled on remote host) leaves state untouched
    let invalid_host = SaveDbConfigInput {
        host: "".to_string(),
        port: 5433,
        user: "telemetry".to_string(),
        password: None,
        clear_password: false,
        dbname: "hydrive_db".to_string(),
        tls_mode: DbTlsMode::Auto,
    };
    assert!(apply_db_config(invalid_host, &db_state).is_err());
    assert!(!config_rx.has_changed().unwrap());

    let invalid_remote_no_tls = SaveDbConfigInput {
        host: "192.168.10.21".to_string(),
        port: 5433,
        user: "telemetry".to_string(),
        password: None,
        clear_password: false,
        dbname: "hydrive_db".to_string(),
        tls_mode: DbTlsMode::Disable,
    };
    assert!(apply_db_config(invalid_remote_no_tls, &db_state).is_err());
    assert!(!config_rx.has_changed().unwrap());

    // 6. Clearing password removes it from credential store
    let clear_pw = SaveDbConfigInput {
        host: "localhost".to_string(),
        port: 5432,
        user: "postgres".to_string(),
        password: None,
        clear_password: true,
        dbname: "engine_db".to_string(),
        tls_mode: DbTlsMode::Auto,
    };
    apply_db_config(clear_pw, &db_state).unwrap();
    assert_eq!(cred_store.get_password().unwrap(), None);
    let received3 = config_rx.borrow_and_update().clone();
    assert_eq!(received3.password, "");

    // 7. Verify manual disconnect and reconnect flags & status
    let disc = disconnect_db_state(&db_state);
    assert!(!disc.connected);
    assert_eq!(disc.message, "Rozłączono ręcznie");
    assert!(db_state.manual_disconnected.load(Ordering::SeqCst));

    reconnect_db_state(&db_state);
    assert!(!db_state.manual_disconnected.load(Ordering::SeqCst));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn integration_legacy_localstorage_migration() {
    let temp_dir = std::env::temp_dir().join(format!(
        "engine_diag_legacy_mig_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let cfg_path = temp_dir.join("db_config.json");

    let cred_store = Arc::new(MemoryCredentialStore::default());
    let (config_tx, mut config_rx) = tokio::sync::watch::channel(DbConfig::default());
    let db_state = DbConfigState {
        tx: config_tx,
        status: Arc::new(RwLock::new(DbStatus {
            connected: false,
            message: "Init".to_string(),
        })),
        manual_disconnected: Arc::new(AtomicBool::new(false)),
        config_path: cfg_path.clone(),
        cred_store: cred_store.clone(),
    };

    let migrated = migrate_legacy_db_config_state(
        LegacyDbConfigInput {
            host: Some("10.0.0.50".to_string()),
            port: Some(5435),
            user: Some("legacy_user".to_string()),
            password: Some("legacy_secret".to_string()),
            dbname: Some("legacy_db".to_string()),
            tls_mode: None,
        },
        &db_state,
    )
    .unwrap();
    assert!(migrated);
    assert!(config_rx.has_changed().unwrap());

    let active = config_rx.borrow_and_update().clone();
    assert_eq!(active.host, "10.0.0.50");
    assert_eq!(active.port, 5435);
    assert_eq!(active.user, "legacy_user");
    assert_eq!(active.password, "legacy_secret");
    assert_eq!(active.dbname, "legacy_db");
    assert_eq!(active.tls_mode, DbTlsMode::Auto);
    assert!(should_use_tls(&active));

    assert_eq!(
        cred_store.get_password().unwrap().as_deref(),
        Some("legacy_secret")
    );
    let raw_json = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!raw_json.contains("legacy_secret"));

    // Second migration call must be a no-op since config & secret already exist
    let migrated_again = migrate_legacy_db_config_state(
        LegacyDbConfigInput {
            host: Some("other-host".to_string()),
            password: Some("other_secret".to_string()),
            ..Default::default()
        },
        &db_state,
    )
    .unwrap();
    assert!(!migrated_again);
    assert_eq!(
        cred_store.get_password().unwrap().as_deref(),
        Some("legacy_secret")
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn integration_can_state_and_commands_without_hardware() {
    let can_state = CanState::new(Arc::new(RwLock::new(None)), Arc::new(AtomicBool::new(false)));

    assert!(!read_can_status(&can_state));
    let info = read_can_connection_info(&can_state);
    assert!(!info.connected);
    assert_eq!(info.channel, None);
    assert_eq!(format_pcan_channel_label(0x51), "PCAN_USBBUS1 (0x51)");
    assert_eq!(format_pcan_channel_label(0x52), "PCAN_USBBUS2 (0x52)");

    let cmd_err = execute_fccu_command("main_valve", true, &can_state).unwrap_err();
    assert!(cmd_err.contains("Brak adaptera PCAN-USB"));

    let unknown_err = execute_fccu_command("non_existent", true, &can_state).unwrap_err();
    assert!(unknown_err.contains("Nieznana komenda FCCU"));

    let settings_err = execute_fccu_settings(2, 60, 100, 50, 10, &can_state).unwrap_err();
    assert!(settings_err.contains("Brak adaptera PCAN-USB"));

    let lighting_err =
        execute_lighting(true, false, true, false, false, false, &can_state).unwrap_err();
    assert!(lighting_err.contains("Brak adaptera PCAN-USB"));
}

#[test]
fn integration_dbc_multi_frame_stream_and_json_ipc_serialization() {
    let parser = create_dbc_parser();
    let mut accumulated = CanReadData::default();

    let frames: Vec<(u32, [u8; 8])> = vec![
        // MCU_ANALOG_POWERTRAIN (0x105 with extended ID flag)
        (0x8000_0105, {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&28000i16.to_le_bytes()); // 28.0 V SC
            b[2..4].copy_from_slice(&500i16.to_le_bytes());   // 5.0 A SC
            b[4..6].copy_from_slice(&10000i16.to_le_bytes()); // 10.0 A MC
            b[6..8].copy_from_slice(&31000i16.to_le_bytes()); // 31.0 V MC
            b
        }),
        // MCU_ANALOG_DRIVE (0x107)
        (0x107, {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&2800u16.to_le_bytes());
            b[2..4].copy_from_slice(&3500u16.to_le_bytes());
            b
        }),
        // FCCU_POWER (0x503)
        (0x503, {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&4600i16.to_le_bytes()); // 46.0 V
            b[2..4].copy_from_slice(&1200i16.to_le_bytes()); // 12.0 A -> 552 W
            b
        }),
        // FCCU_ENVIRONMENT (0x504)
        (0x504, {
            let mut b = [0u8; 8];
            b[0..2].copy_from_slice(&6150i16.to_le_bytes()); // 61.5 C
            b
        }),
    ];

    for (id, payload) in &frames {
        decode_can_frame(&parser, &mut accumulated, *id, payload);
    }

    // Verify JSON serialization matches the contract expected by Svelte frontend
    let json = serde_json::to_value(&accumulated).expect("CanReadData must serialize to JSON");
    assert_eq!(json["sc_voltage"], 28.0);
    assert_eq!(json["mc_supply_voltage"], 31.0);
    assert_eq!(json["rpm"], 2800.0);
    assert_eq!(json["fc_output_voltage"], 46.0);
    assert_eq!(json["fc_w"], 552.0);
    assert_eq!(json["fc_temp"], 61.5);

    let engine_sample = EngineData {
        voltage1: 48.0,
        rpm: 1500.0,
        ..Default::default()
    };
    let engine_json = serde_json::to_string(&engine_sample).unwrap();
    let roundtrip: EngineData = serde_json::from_str(&engine_json).unwrap();
    assert_eq!(roundtrip, engine_sample);
}
