use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

pub const KEYRING_SERVICE: &str = "com.hp.engine-diag.postgres";
pub const KEYRING_ACCOUNT: &str = "postgres_password";
pub const DB_CONFIG_FILENAME: &str = "db_config.json";

const LEGACY_PG_ENV_KEYS: &[&str] = &[
    "PG_HOST",
    "PG_PORT",
    "PG_USER",
    "PG_PASSWORD",
    "PG_DBNAME",
];

// ── TLS mode & host classification ──

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum DbTlsMode {
    /// Require TLS for remote hosts; allow plaintext for local loopback hosts.
    #[default]
    Auto,
    /// Always require TLS (both local and remote hosts).
    Require,
    /// Disable TLS (only permitted for local loopback hosts).
    Disable,
}

/// Returns `true` if `host` refers to the local loopback interface (`localhost`, `*.localhost`, `127.x.x.x`, `::1`).
pub fn is_local_host(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();

    if normalized.is_empty() {
        return false;
    }
    if normalized == "localhost" || normalized.ends_with(".localhost") {
        return true;
    }
    normalized
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Determines whether TLS must be used for the given PostgreSQL configuration.
pub fn should_use_tls(cfg: &DbConfig) -> bool {
    match cfg.tls_mode {
        DbTlsMode::Require => true,
        DbTlsMode::Auto => !is_local_host(&cfg.host),
        DbTlsMode::Disable => !is_local_host(&cfg.host),
    }
}

// ── Configuration models ──

/// Full runtime PostgreSQL configuration (password kept in memory only, never serialized to disk).
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct DbConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub password: String,
    pub dbname: String,
    #[serde(default)]
    pub tls_mode: DbTlsMode,
}

impl fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", if self.password.is_empty() { &"" } else { &"***" })
            .field("dbname", &self.dbname)
            .field("tls_mode", &self.tls_mode)
            .finish()
    }
}

impl Default for DbConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            port: 5432,
            user: "postgres".to_string(),
            password: String::new(),
            dbname: "engine_db".to_string(),
            tls_mode: DbTlsMode::Auto,
        }
    }
}

/// Non-secret configuration persisted as a single JSON file in the user's app config directory.
/// Structurally omits the password so it can never be written to disk in plaintext.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PersistedDbConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub dbname: String,
    #[serde(default)]
    pub tls_mode: DbTlsMode,
}

impl From<&DbConfig> for PersistedDbConfig {
    fn from(cfg: &DbConfig) -> Self {
        Self {
            host: cfg.host.trim().to_string(),
            port: cfg.port,
            user: cfg.user.trim().to_string(),
            dbname: cfg.dbname.trim().to_string(),
            tls_mode: cfg.tls_mode,
        }
    }
}

impl Default for PersistedDbConfig {
    fn default() -> Self {
        PersistedDbConfig::from(&DbConfig::default())
    }
}

/// Public DTO returned to the frontend — never exposes the stored password.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DbConfigPublic {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub dbname: String,
    pub tls_mode: DbTlsMode,
    pub has_password: bool,
}

impl From<&DbConfig> for DbConfigPublic {
    fn from(cfg: &DbConfig) -> Self {
        Self {
            host: cfg.host.clone(),
            port: cfg.port,
            user: cfg.user.clone(),
            dbname: cfg.dbname.clone(),
            tls_mode: cfg.tls_mode,
            has_password: !cfg.password.is_empty(),
        }
    }
}

/// Input accepted from the frontend when saving DB configuration.
#[derive(Serialize, Deserialize, Clone)]
pub struct SaveDbConfigInput {
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub clear_password: bool,
    pub dbname: String,
    #[serde(default)]
    pub tls_mode: DbTlsMode,
}

/// Legacy `localStorage` payload sent once from the frontend for one-time migration.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct LegacyDbConfigInput {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub dbname: Option<String>,
    #[serde(default)]
    pub tls_mode: Option<DbTlsMode>,
}

// ── OS Credential Store abstraction ──

pub trait CredentialStore: Send + Sync {
    fn get_password(&self) -> Result<Option<String>, String>;
    fn set_password(&self, password: &str) -> Result<(), String>;
    fn delete_password(&self) -> Result<(), String>;
}

/// Production credential store backed by the OS keyring
/// (Windows Credential Manager, macOS Keychain, Linux Secret Service).
pub struct OsKeyringStore {
    service: String,
    account: String,
}

impl Default for OsKeyringStore {
    fn default() -> Self {
        Self {
            service: KEYRING_SERVICE.to_string(),
            account: KEYRING_ACCOUNT.to_string(),
        }
    }
}

impl OsKeyringStore {
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }

    fn entry(&self) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, &self.account)
            .map_err(|e| format!("Błąd inicjalizacji magazynu poświadczeń: {}", e))
    }
}

impl CredentialStore for OsKeyringStore {
    fn get_password(&self) -> Result<Option<String>, String> {
        let entry = self.entry()?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(pw)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("Błąd odczytu hasła z magazynu poświadczeń: {}", e)),
        }
    }

    fn set_password(&self, password: &str) -> Result<(), String> {
        if password.is_empty() {
            return self.delete_password();
        }
        let entry = self.entry()?;
        entry
            .set_password(password)
            .map_err(|e| format!("Błąd zapisu hasła do magazynu poświadczeń: {}", e))
    }

    fn delete_password(&self) -> Result<(), String> {
        let entry = self.entry()?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("Błąd usuwania hasła z magazynu poświadczeń: {}", e)),
        }
    }
}

/// In-memory credential store for deterministic unit and integration tests.
#[derive(Default)]
pub struct MemoryCredentialStore {
    secret: Mutex<Option<String>>,
}

impl MemoryCredentialStore {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            secret: Mutex::new(initial.filter(|s| !s.is_empty())),
        }
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get_password(&self) -> Result<Option<String>, String> {
        Ok(self.secret.lock().map_err(|e| e.to_string())?.clone())
    }

    fn set_password(&self, password: &str) -> Result<(), String> {
        let mut guard = self.secret.lock().map_err(|e| e.to_string())?;
        if password.is_empty() {
            *guard = None;
        } else {
            *guard = Some(password.to_string());
        }
        Ok(())
    }

    fn delete_password(&self) -> Result<(), String> {
        let mut guard = self.secret.lock().map_err(|e| e.to_string())?;
        *guard = None;
        Ok(())
    }
}

// ── Single non-secret config file in user directory ──

/// Resolves the single non-secret config file path inside the user's config directory.
pub fn resolve_db_config_path(app_config_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = app_config_dir {
        return dir.join(DB_CONFIG_FILENAME);
    }

    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);

    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);

    base.join("com.hp.engine-diag").join(DB_CONFIG_FILENAME)
}

pub fn load_persisted_db_config(path: &Path) -> Option<PersistedDbConfig> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<PersistedDbConfig>(&raw).ok()
}

pub fn save_persisted_db_config(path: &Path, cfg: &PersistedDbConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Błąd tworzenia katalogu konfiguracji '{}': {}", parent.display(), e))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Błąd serializacji konfiguracji bazy: {}", e))?;

    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, json)
        .map_err(|e| format!("Błąd zapisu pliku konfiguracji bazy: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }

    if let Err(_rename_err) = std::fs::rename(&tmp_path, path) {
        // Fallback if rename across existing target fails on some Windows setups
        let content = std::fs::read(&tmp_path)
            .map_err(|e| format!("Błąd odczytu pliku tymczasowego konfiguracji: {}", e))?;
        std::fs::write(path, content)
            .map_err(|e| format!("Błąd zapisu pliku konfiguracji bazy: {}", e))?;
        let _ = std::fs::remove_file(&tmp_path);
    }

    Ok(())
}

// ── Validation ──

/// Validates PostgreSQL connection settings before saving.
pub fn validate_db_config(config: &DbConfig) -> Result<(), String> {
    if config.host.trim().is_empty() {
        return Err("Host nie może być pusty".to_string());
    }
    if config.port == 0 {
        return Err("Port musi być w zakresie 1-65535".to_string());
    }
    if config.dbname.trim().is_empty() {
        return Err("Nazwa bazy danych nie może być pusta".to_string());
    }
    if config.user.trim().is_empty() {
        return Err("Użytkownik nie może być pusty".to_string());
    }
    if !is_local_host(&config.host) && config.tls_mode == DbTlsMode::Disable {
        return Err(
            "Połączenie ze zdalną bazą danych wymaga szyfrowania TLS (tryb 'Wyłączony' jest dozwolony tylko dla localhost)."
                .to_string(),
        );
    }
    Ok(())
}

// ── Legacy .env migration & plaintext scrubbing ──

#[derive(Default)]
struct LegacyEnvExtract {
    host: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    dbname: Option<String>,
}

impl LegacyEnvExtract {
    fn has_any_non_secret(&self) -> bool {
        self.host.is_some() || self.port.is_some() || self.user.is_some() || self.dbname.is_some()
    }
}

fn read_legacy_env_file(path: &Path) -> Option<LegacyEnvExtract> {
    if !path.is_file() {
        return None;
    }
    let iter = dotenvy::from_path_iter(path).ok()?;
    let mut out = LegacyEnvExtract::default();
    let mut found_any = false;
    for item in iter.flatten() {
        match item.0.as_str() {
            "PG_HOST" => {
                out.host = Some(item.1);
                found_any = true;
            }
            "PG_PORT" => {
                if let Ok(p) = item.1.parse::<u16>() {
                    out.port = Some(p);
                }
                found_any = true;
            }
            "PG_USER" => {
                out.user = Some(item.1);
                found_any = true;
            }
            "PG_PASSWORD" => {
                out.password = Some(item.1);
                found_any = true;
            }
            "PG_DBNAME" => {
                out.dbname = Some(item.1);
                found_any = true;
            }
            _ => {}
        }
    }
    found_any.then_some(out)
}

/// Removes `PG_*` lines from a legacy `.env` file while preserving any unrelated variables
/// (such as `PCAN_CHANNEL` or `DBC_FILE_PATH`). If no variables remain, deletes the file.
pub fn scrub_pg_keys_from_env_file(path: &Path) -> Result<bool, String> {
    if !path.is_file() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Błąd odczytu pliku '{}': {}", path.display(), e))?;

    let mut kept_lines: Vec<&str> = Vec::new();
    let mut removed_any = false;

    for line in content.lines() {
        let trimmed = line.trim_start();
        let candidate = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim_start();
        let is_pg_key = LEGACY_PG_ENV_KEYS.iter().any(|key| {
            candidate
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        });
        if is_pg_key {
            removed_any = true;
        } else {
            kept_lines.push(line);
        }
    }

    if !removed_any {
        return Ok(false);
    }

    let has_remaining_content = kept_lines
        .iter()
        .any(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        });

    if !has_remaining_content {
        std::fs::remove_file(path)
            .map_err(|e| format!("Błąd usuwania starego pliku '{}': {}", path.display(), e))?;
    } else {
        let mut new_content = kept_lines.join("\n");
        if !new_content.ends_with('\n') {
            new_content.push('\n');
        }
        std::fs::write(path, new_content)
            .map_err(|e| format!("Błąd aktualizacji pliku '{}': {}", path.display(), e))?;
    }

    Ok(true)
}

/// Default legacy `.env` locations used by previous versions of the application.
pub fn default_legacy_env_paths() -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(".env"), PathBuf::from("../.env")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let exe_env = dir.join(".env");
            if !paths.contains(&exe_env) {
                paths.push(exe_env);
            }
        }
    }
    paths
}

/// Loads DB configuration from the single user-dir config file + OS credential store,
/// automatically migrating and scrubbing any legacy plaintext `.env` files.
pub fn load_or_migrate_db_config(
    config_path: &Path,
    legacy_env_paths: &[PathBuf],
    cred_store: &dyn CredentialStore,
) -> DbConfig {
    let mut persisted = load_persisted_db_config(config_path);
    let mut stored_password = match cred_store.get_password() {
        Ok(pw) => pw.unwrap_or_default(),
        Err(e) => {
            eprintln!("[DB] Ostrzeżenie odczytu hasła z magazynu poświadczeń: {}", e);
            String::new()
        }
    };

    for env_path in legacy_env_paths {
        let Some(extracted) = read_legacy_env_file(env_path) else {
            continue;
        };

        let mut safe_to_scrub = true;

        // 1. Migrate non-secret fields to the single JSON config file if it doesn't exist yet
        if persisted.is_none() && extracted.has_any_non_secret() {
            let defaults = PersistedDbConfig::default();
            let migrated = PersistedDbConfig {
                host: extracted.host.unwrap_or(defaults.host).trim().to_string(),
                port: extracted.port.unwrap_or(defaults.port),
                user: extracted.user.unwrap_or(defaults.user).trim().to_string(),
                dbname: extracted.dbname.unwrap_or(defaults.dbname).trim().to_string(),
                tls_mode: DbTlsMode::Auto,
            };
            match save_persisted_db_config(config_path, &migrated) {
                Ok(()) => {
                    println!(
                        "[DB] Zmigrowano konfigurację bazy z '{}' do '{}'",
                        env_path.display(),
                        config_path.display()
                    );
                    persisted = Some(migrated);
                }
                Err(e) => {
                    eprintln!("[DB] Błąd migracji konfiguracji z '{}': {}", env_path.display(), e);
                    safe_to_scrub = false;
                }
            }
        }

        // 2. Migrate plaintext password to OS credential store if keyring has none yet
        if let Some(pw) = extracted.password.filter(|p| !p.is_empty()) {
            if stored_password.is_empty() {
                match cred_store.set_password(&pw) {
                    Ok(()) => {
                        println!(
                            "[DB] Zmigrowano hasło PostgreSQL z '{}' do systemowego magazynu poświadczeń",
                            env_path.display()
                        );
                        stored_password = pw;
                    }
                    Err(e) => {
                        eprintln!(
                            "[DB] Nie udało się zapisać zmigrowanego hasła w magazynie poświadczeń: {}",
                            e
                        );
                        safe_to_scrub = false;
                    }
                }
            }
        }

        // 3. Scrub plaintext PG_* credentials from the legacy .env file
        if safe_to_scrub {
            match scrub_pg_keys_from_env_file(env_path) {
                Ok(true) => {
                    println!(
                        "[DB] Usunięto jawne dane PostgreSQL z pliku '{}'",
                        env_path.display()
                    );
                }
                Ok(false) => {}
                Err(e) => {
                    eprintln!("[DB] Ostrzeżenie czyszczenia '{}': {}", env_path.display(), e);
                }
            }
        }
    }

    let final_persisted = persisted.unwrap_or_default();
    DbConfig {
        host: final_persisted.host,
        port: final_persisted.port,
        user: final_persisted.user,
        password: stored_password,
        dbname: final_persisted.dbname,
        tls_mode: final_persisted.tls_mode,
    }
}

// ── PostgreSQL client config & TLS connector ──

pub fn build_pg_config(cfg: &DbConfig) -> tokio_postgres::Config {
    let mut pg_cfg = tokio_postgres::Config::new();
    pg_cfg
        .host(cfg.host.trim())
        .port(cfg.port)
        .user(cfg.user.trim())
        .dbname(cfg.dbname.trim())
        .connect_timeout(Duration::from_secs(5));

    if !cfg.password.is_empty() {
        pg_cfg.password(&cfg.password);
    }

    if should_use_tls(cfg) {
        pg_cfg.ssl_mode(SslMode::Require);
    } else {
        pg_cfg.ssl_mode(SslMode::Disable);
    }

    pg_cfg
}

/// Builds a `rustls`-based TLS connector using the operating system's trusted root certificates.
pub fn build_rustls_connector() -> Result<MakeRustlsConnect, String> {
    let mut root_store = rustls::RootCertStore::empty();
    let native_certs = rustls_native_certs::load_native_certs();

    let mut loaded = 0usize;
    for cert in native_certs.certs {
        if root_store.add(cert).is_ok() {
            loaded += 1;
        }
    }

    if loaded == 0 {
        let err_detail = native_certs
            .errors
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "brak zaufanych certyfikatów głównych w systemie".to_string());
        return Err(format!("Nie udało się załadować certyfikatów TLS: {}", err_detail));
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("Błąd konfiguracji protokołów TLS: {}", e))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

    Ok(MakeRustlsConnect::new(tls_config))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "engine_diag_{}_{}_{}",
            prefix,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_is_local_host_and_tls_policy() {
        assert!(is_local_host("localhost"));
        assert!(is_local_host("LOCALHOST"));
        assert!(is_local_host("127.0.0.1"));
        assert!(is_local_host("127.0.1.1"));
        assert!(is_local_host("::1"));
        assert!(is_local_host("[::1]"));
        assert!(is_local_host("db.localhost"));

        assert!(!is_local_host("192.168.10.20"));
        assert!(!is_local_host("10.0.0.15"));
        assert!(!is_local_host("db.hydrive.example.com"));
        assert!(!is_local_host(""));

        let local_auto = DbConfig {
            host: "localhost".into(),
            tls_mode: DbTlsMode::Auto,
            ..Default::default()
        };
        assert!(!should_use_tls(&local_auto));

        let local_req = DbConfig {
            host: "127.0.0.1".into(),
            tls_mode: DbTlsMode::Require,
            ..Default::default()
        };
        assert!(should_use_tls(&local_req));

        let remote_auto = DbConfig {
            host: "192.168.1.50".into(),
            tls_mode: DbTlsMode::Auto,
            ..Default::default()
        };
        assert!(should_use_tls(&remote_auto));
        assert!(validate_db_config(&remote_auto).is_ok());

        let remote_disabled = DbConfig {
            host: "192.168.1.50".into(),
            tls_mode: DbTlsMode::Disable,
            ..Default::default()
        };
        assert!(validate_db_config(&remote_disabled).is_err());
    }

    #[test]
    fn test_persisted_config_never_contains_password() {
        let dir = unique_temp_dir("no_pw_on_disk");
        let cfg_path = dir.join("db_config.json");

        let full = DbConfig {
            host: "db.example.com".into(),
            port: 5433,
            user: "telemetry".into(),
            password: "super_secret_password_123".into(),
            dbname: "hydrive".into(),
            tls_mode: DbTlsMode::Require,
        };
        let persisted = PersistedDbConfig::from(&full);
        save_persisted_db_config(&cfg_path, &persisted).unwrap();

        let raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(!raw.contains("super_secret_password_123"));
        assert!(!raw.contains("password"));

        let loaded = load_persisted_db_config(&cfg_path).unwrap();
        assert_eq!(loaded, persisted);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_env_migration_moves_password_to_keyring_and_scrubs_env() {
        let dir = unique_temp_dir("env_migration");
        let cfg_path = dir.join("db_config.json");
        let legacy_env = dir.join(".env");

        std::fs::write(
            &legacy_env,
            "PCAN_CHANNEL=1\nPG_HOST=\"10.20.30.40\"\nPG_PORT=5434\nPG_USER=\"eng\"\nPG_PASSWORD=\"p@ss#word \\$123 \\\"quoted\\\"\"\nPG_DBNAME=\"telemetry_db\"\n",
        )
        .unwrap();

        let cred_store = MemoryCredentialStore::default();
        let loaded = load_or_migrate_db_config(&cfg_path, &[legacy_env.clone()], &cred_store);

        assert_eq!(loaded.host, "10.20.30.40");
        assert_eq!(loaded.port, 5434);
        assert_eq!(loaded.user, "eng");
        assert_eq!(loaded.password, "p@ss#word $123 \"quoted\"");
        assert_eq!(loaded.dbname, "telemetry_db");
        assert_eq!(loaded.tls_mode, DbTlsMode::Auto);
        assert!(should_use_tls(&loaded));

        // Password stored in credential store
        assert_eq!(
            cred_store.get_password().unwrap().as_deref(),
            Some("p@ss#word $123 \"quoted\"")
        );

        // Single JSON config file created without password
        let json_raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(json_raw.contains("10.20.30.40"));
        assert!(!json_raw.contains("p@ss#word"));

        // Legacy .env scrubbed of PG_* keys, but PCAN_CHANNEL preserved
        let env_after = std::fs::read_to_string(&legacy_env).unwrap();
        assert!(env_after.contains("PCAN_CHANNEL=1"));
        assert!(!env_after.contains("PG_PASSWORD"));
        assert!(!env_after.contains("PG_HOST"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_env_migration_deletes_env_when_only_pg_keys_present() {
        let dir = unique_temp_dir("env_delete");
        let cfg_path = dir.join("db_config.json");
        let legacy_env = dir.join(".env");

        std::fs::write(
            &legacy_env,
            "PG_HOST=\"localhost\"\nPG_PORT=5432\nPG_USER=\"postgres\"\nPG_PASSWORD=\"legacy_pw\"\nPG_DBNAME=\"engine_db\"\n",
        )
        .unwrap();

        let cred_store = MemoryCredentialStore::default();
        let loaded = load_or_migrate_db_config(&cfg_path, &[legacy_env.clone()], &cred_store);

        assert_eq!(loaded.password, "legacy_pw");
        assert!(!legacy_env.exists(), "Legacy .env with only PG_* keys should be removed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_debug_redacts_password() {
        let cfg = DbConfig {
            password: "top_secret_pw".into(),
            ..Default::default()
        };
        let debug_str = format!("{:?}", cfg);
        assert!(!debug_str.contains("top_secret_pw"));
        assert!(debug_str.contains("***"));
    }

    #[test]
    fn test_build_rustls_connector_loads_system_roots() {
        let connector = build_rustls_connector();
        assert!(connector.is_ok(), "System root certificates should load: {:?}", connector.err());
    }
}
