//! Saved connections that survive restarts.
//!
//! Connection details (never passwords) live in `connections.json` in the
//! user's settings folder (on macOS `~/Library/Application Support/Rowcraft`).
//! Passwords go to the operating system's secure store: the macOS Keychain,
//! Windows Credential Manager or the Secret Service on Linux.

use crate::clickhouse::ChSettings;
use crate::db::{DataSource, PgSettings};
use crate::mssql::MsSettings;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Name under which passwords are filed in the system's secure store.
const KEYCHAIN_SERVICE: &str = "Rowcraft";
const FILE_NAME: &str = "connections.json";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Sqlite,
    Postgres,
    Clickhouse,
    Mssql,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// SQLite file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub database: String,
    /// PostgreSQL "prefer" / "require" / "disable", SQL Server "required" / "on" / "off".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tls: String,
    /// ClickHouse over HTTPS.
    #[serde(default)]
    pub https: bool,
    /// SQL Server: trust the server certificate.
    #[serde(default)]
    pub trust_cert: bool,
    /// SQL Server: Windows (NTLM) login.
    #[serde(default)]
    pub windows_auth: bool,
    /// Whether a password is kept in the system's secure store.
    #[serde(default)]
    pub save_password: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct SavedFile {
    version: u32,
    connections: Vec<SavedConnection>,
}

/// A fresh, unique id for a saved connection.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{:x}-{:x}-{:x}", nanos, std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Folder for Rowcraft's settings. `ROWCRAFT_CONFIG_DIR` overrides it.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("ROWCRAFT_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    dirs::config_dir().map(|d| d.join("Rowcraft"))
}

pub fn load_from(dir: &std::path::Path) -> Result<Vec<SavedConnection>, String> {
    let path = dir.join(FILE_NAME);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<SavedFile>(&text)
            .map(|f| f.connections)
            .map_err(|e| format!("Couldn't read saved connections ({}): {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Couldn't read saved connections ({}): {e}", path.display())),
    }
}

/// Write the list safely: to a temporary file first, then swapped into place,
/// readable only by the current user.
pub fn save_to(dir: &std::path::Path, list: &[SavedConnection]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(&SavedFile { version: 1, connections: list.to_vec() }).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{FILE_NAME}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| format!("Couldn't save connections: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, dir.join(FILE_NAME)).map_err(|e| format!("Couldn't save connections: {e}"))
}

pub fn load() -> Result<Vec<SavedConnection>, String> {
    match config_dir() {
        Some(d) => load_from(&d),
        None => Ok(Vec::new()),
    }
}

pub fn save(list: &[SavedConnection]) -> Result<(), String> {
    let dir = config_dir().ok_or("No settings folder is available on this computer")?;
    save_to(&dir, list)
}

fn entry(id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("connection:{id}")).map_err(|e| e.to_string())
}

/// Store a password in the system's secure store.
pub fn set_password(id: &str, password: &str) -> Result<(), String> {
    entry(id)?.set_password(password).map_err(|e| e.to_string())
}

/// The stored password, if there is one.
pub fn get_password(id: &str) -> Option<String> {
    entry(id).ok()?.get_password().ok()
}

/// Remove a stored password (no error if there was none).
pub fn delete_password(id: &str) -> Result<(), String> {
    match entry(id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

impl SavedConnection {
    fn base(id: String, name: String, kind: Kind) -> Self {
        SavedConnection {
            id,
            name,
            kind,
            path: String::new(),
            host: String::new(),
            port: 0,
            user: String::new(),
            database: String::new(),
            tls: String::new(),
            https: false,
            trust_cert: false,
            windows_auth: false,
            save_password: false,
        }
    }

    pub fn sqlite(id: String, name: String, path: &str) -> Self {
        SavedConnection { path: path.to_string(), ..Self::base(id, name, Kind::Sqlite) }
    }

    pub fn postgres(id: String, name: String, s: &PgSettings, save_password: bool) -> Self {
        SavedConnection {
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            database: s.database.clone(),
            tls: s.ssl.clone(),
            save_password,
            ..Self::base(id, name, Kind::Postgres)
        }
    }

    pub fn clickhouse(id: String, name: String, s: &ChSettings, save_password: bool) -> Self {
        SavedConnection {
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            database: s.database.clone(),
            https: s.https,
            save_password,
            ..Self::base(id, name, Kind::Clickhouse)
        }
    }

    pub fn mssql(id: String, name: String, s: &MsSettings, save_password: bool) -> Self {
        SavedConnection {
            host: s.host.clone(),
            port: s.port,
            user: s.user.clone(),
            database: s.database.clone(),
            tls: s.encrypt.clone(),
            trust_cert: s.trust_cert,
            windows_auth: s.windows_auth,
            save_password,
            ..Self::base(id, name, Kind::Mssql)
        }
    }

    pub fn pg_settings(&self, password: String) -> PgSettings {
        PgSettings {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            password,
            database: self.database.clone(),
            ssl: if self.tls.is_empty() { "prefer".into() } else { self.tls.clone() },
        }
    }

    pub fn ch_settings(&self, password: String) -> ChSettings {
        ChSettings { host: self.host.clone(), port: self.port, user: self.user.clone(), password, database: self.database.clone(), https: self.https }
    }

    pub fn ms_settings(&self, password: String) -> MsSettings {
        MsSettings {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            password,
            database: self.database.clone(),
            windows_auth: self.windows_auth,
            encrypt: if self.tls.is_empty() { "required".into() } else { self.tls.clone() },
            trust_cert: self.trust_cert,
        }
    }

    /// The stored password, when one was saved.
    pub fn password(&self) -> String {
        if self.save_password {
            get_password(&self.id).unwrap_or_default()
        } else {
            String::new()
        }
    }

    /// Short description for the explorer and tooltips.
    pub fn describe(&self) -> String {
        match self.kind {
            Kind::Sqlite => self.path.clone(),
            _ => format!("{}@{}:{}/{}", self.user, self.host, self.port, self.database),
        }
    }

    /// Open the connection (asking the secure store for the password).
    pub fn connect(&self) -> Result<DataSource, String> {
        let mut ds = match self.kind {
            Kind::Sqlite => {
                let p = PathBuf::from(&self.path);
                if !p.exists() {
                    return Err(format!("The file {} no longer exists", self.path));
                }
                DataSource::open(p)?
            }
            Kind::Postgres => DataSource::postgres(self.pg_settings(self.password()))?,
            Kind::Clickhouse => DataSource::clickhouse(self.ch_settings(self.password()))?,
            Kind::Mssql => DataSource::mssql(self.ms_settings(self.password()))?,
        };
        ds.name = self.name.clone();
        ds.saved_id = Some(self.id.clone());
        Ok(ds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_without_passwords_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("rowcraft-test-{}", new_id()));
        let pg = PgSettings { password: "hunter2".into(), ..PgSettings::default() };
        let ms = MsSettings { password: "Secret!1".into(), trust_cert: false, ..MsSettings::default() };
        let list = vec![
            SavedConnection::sqlite(new_id(), "local".into(), "/tmp/a.db"),
            SavedConnection::postgres(new_id(), "prod".into(), &pg, true),
            SavedConnection::clickhouse(new_id(), "logs".into(), &ChSettings { https: true, port: 8443, ..ChSettings::default() }, false),
            SavedConnection::mssql(new_id(), "erp".into(), &ms, true),
        ];
        assert_ne!(list[0].id, list[1].id);
        save_to(&dir, &list).unwrap();
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!text.contains("hunter2") && !text.contains("Secret!1"), "passwords must never be written to the file");
        let back = load_from(&dir).unwrap();
        assert_eq!(back, list);
        assert_eq!(back[1].pg_settings("x".into()).ssl, "prefer");
        assert_eq!(back[3].ms_settings(String::new()).encrypt, "required");
        assert!(!back[3].ms_settings(String::new()).trust_cert);
        assert!(back[2].ch_settings(String::new()).https);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(FILE_NAME)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(load_from(&dir.join("missing")).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Uses the real system keychain; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let id = format!("selftest-{}", new_id());
        set_password(&id, "pa55word").unwrap();
        assert_eq!(get_password(&id).as_deref(), Some("pa55word"));
        delete_password(&id).unwrap();
        assert_eq!(get_password(&id), None);
        delete_password(&id).unwrap();
    }
}
