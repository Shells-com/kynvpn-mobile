//! What the app keeps between runs, and shares between the UI and the VPN
//! service: settings and caches as files in one directory, secrets in the
//! platform's secure store.
//!
//! On Android the UI and the service are one process with one files
//! directory. On iOS they are two, sharing the app group's container and a
//! keychain access group.

use crate::api::{Account, Token};
use crate::config::{ConfigError, TunnelConfig};
use crate::regions::ServerList;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// The Keychain, the Android Keystore; a map in tests.
pub trait Secrets: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, key: &str, value: &[u8]) -> Result<(), String>;
    fn remove(&self, key: &str) -> Result<(), String>;
}

/// Secrets in memory, for tests and the desktop preview.
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, Vec<u8>>>);

impl Secrets for MemorySecrets {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().expect("secrets").get(key).cloned())
    }
    fn set(&self, key: &str, value: &[u8]) -> Result<(), String> {
        self.0
            .lock()
            .expect("secrets")
            .insert(key.into(), value.into());
        Ok(())
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        self.0.lock().expect("secrets").remove(key);
        Ok(())
    }
}

/// What the tunnel connects with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A Kyn VPN account: a location from the server list.
    #[default]
    Account,
    /// A WireGuard configuration file the user imported.
    Imported,
}

/// The user's choices. Unknown fields are dropped and missing ones default,
/// so a file from another version of the app still reads.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    /// The chosen region's id; `None` is "Automatic".
    pub location: Option<String>,
    pub favourites: Vec<String>,
    /// DNS servers to use instead of the VPN's.
    pub custom_dns: Vec<IpAddr>,
    /// Keep local networks out of the tunnel.
    pub allow_lan: bool,
    /// Android: packages whose traffic stays out of the tunnel.
    pub excluded_apps: Vec<String>,
    /// iOS: send everything through the tunnel and block traffic while it is
    /// down (`includeAllNetworks`). Android has its own switch for this in
    /// the system's VPN settings.
    pub kill_switch: bool,
    /// iOS: connect on demand whenever there is a network.
    pub on_demand: bool,
    /// The imported configuration's name, to show.
    pub imported_name: Option<String>,
}

const SETTINGS: &str = "settings.json";
const ACCOUNT: &str = "account.json";
const LIST: &str = "servers.v6";
const STATUS: &str = "status.json";
const SECRET_TOKEN: &str = "account-token";
const SECRET_CONFIG: &str = "imported-config";

/// How old a cached server list may be before a connect fetches a new one
/// first (an older one is still used when the fetch fails).
pub const LIST_MAX_AGE: Duration = Duration::from_secs(6 * 3600);

#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
    secrets: Arc<dyn Secrets>,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>, secrets: Arc<dyn Secrets>) -> Self {
        Self {
            dir: dir.into(),
            secrets,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // ---- Files ---------------------------------------------------------

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.dir.join(name)).ok()
    }

    /// Write to the side and rename, so a reader (the other process, on
    /// iOS) never sees half a file.
    fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, self.dir.join(name)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.dir.join(name));
    }

    pub fn settings(&self) -> Settings {
        self.read(SETTINGS)
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, s: &Settings) -> io::Result<()> {
        self.write(SETTINGS, &serde_json::to_vec_pretty(s).expect("settings"))
    }

    /// The account as last fetched, to show before (or without) a network.
    pub fn account(&self) -> Option<Account> {
        serde_json::from_slice(&self.read(ACCOUNT)?).ok()
    }

    pub fn save_account(&self, a: &Account) -> io::Result<()> {
        self.write(ACCOUNT, &serde_json::to_vec(a).expect("account"))
    }

    /// The cached server list and its age. Verified again on the way in: the
    /// cache is a file anyone who can write the directory could change.
    pub fn server_list(&self) -> Option<(ServerList, Duration)> {
        let path = self.dir.join(LIST);
        let list = ServerList::from_signed(&std::fs::read(&path).ok()?).ok()?;
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .unwrap_or(Duration::MAX);
        Some((list, age))
    }

    /// Cache the list as it was served (document and signature).
    pub fn save_server_list(&self, signed: &[u8]) -> io::Result<()> {
        self.write(LIST, signed)
    }

    /// The service's status, for a UI in another process (iOS).
    pub fn status_json(&self) -> Option<String> {
        String::from_utf8(self.read(STATUS)?).ok()
    }

    pub fn save_status_json(&self, json: &str) -> io::Result<()> {
        self.write(STATUS, json.as_bytes())
    }

    // ---- Secrets -------------------------------------------------------

    /// The account token. `Err` when the secure store can't be read right
    /// now (a phone not unlocked since it started), which is not "signed
    /// out".
    pub fn token(&self) -> Result<Option<Token>, String> {
        Ok(self
            .secrets
            .get(SECRET_TOKEN)?
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|s| !s.is_empty())
            .map(Token::new))
    }

    pub fn set_token(&self, token: &Token) -> Result<(), String> {
        self.secrets.set(SECRET_TOKEN, token.as_str().as_bytes())
    }

    /// Forget the account: the token and what was cached about it.
    pub fn sign_out(&self) -> Result<(), String> {
        self.remove(ACCOUNT);
        self.secrets.remove(SECRET_TOKEN)
    }

    /// The imported configuration (it holds a private key, so it is a secret).
    pub fn imported(&self) -> Result<Option<String>, String> {
        Ok(self
            .secrets
            .get(SECRET_CONFIG)?
            .and_then(|b| String::from_utf8(b).ok()))
    }

    /// Keep an imported configuration, after checking it is one we can run.
    pub fn import(&self, name: &str, text: &str) -> Result<TunnelConfig, ImportError> {
        let cfg = TunnelConfig::from_wg_quick(text)?;
        self.secrets
            .set(SECRET_CONFIG, text.as_bytes())
            .map_err(ImportError::Store)?;
        let mut s = self.settings();
        s.imported_name = Some(name.to_string());
        s.mode = Mode::Imported;
        self.save_settings(&s)
            .map_err(|e| ImportError::Store(e.to_string()))?;
        Ok(cfg)
    }

    pub fn remove_imported(&self) -> Result<(), String> {
        self.secrets.remove(SECRET_CONFIG)?;
        let mut s = self.settings();
        s.imported_name = None;
        s.mode = Mode::Account;
        self.save_settings(&s).map_err(|e| e.to_string())
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ImportError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("could not be saved: {0}")]
    Store(String),
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A store in a fresh temporary directory, removed when dropped.
    pub struct TempStore {
        pub store: Store,
    }

    impl TempStore {
        pub fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "kynvpn-test-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self {
                store: Store::new(dir, Arc::new(MemorySecrets::default())),
            }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.store.dir());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TempStore;
    use super::*;

    const WG: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\n\
        Address = 10.64.0.2/32\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\n\
        Endpoint = vpn.example.net:51820\nAllowedIPs = 0.0.0.0/0\n";

    #[test]
    fn settings_default_then_round_trip() {
        let t = TempStore::new("settings");
        assert_eq!(t.store.settings(), Settings::default());
        let s = Settings {
            location: Some("tokyo".into()),
            favourites: vec!["tokyo".into()],
            custom_dns: vec!["1.1.1.1".parse().unwrap()],
            allow_lan: true,
            excluded_apps: vec!["com.example".into()],
            ..Settings::default()
        };
        t.store.save_settings(&s).unwrap();
        assert_eq!(t.store.settings(), s);
        // No temporary file is left next to it.
        let names: Vec<_> = std::fs::read_dir(t.store.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["settings.json"]);

        // A file from a newer or older version, or a damaged one.
        std::fs::write(
            t.store.dir().join("settings.json"),
            r#"{"allow_lan":true,"from_the_future":[1]}"#,
        )
        .unwrap();
        assert!(t.store.settings().allow_lan);
        std::fs::write(t.store.dir().join("settings.json"), "{").unwrap();
        assert_eq!(t.store.settings(), Settings::default());
    }

    #[test]
    fn token_and_account() {
        let t = TempStore::new("token");
        assert_eq!(t.store.token(), Ok(None));
        t.store.set_token(&Token::new("abc")).unwrap();
        assert_eq!(t.store.token().unwrap().unwrap().as_str(), "abc");
        // The token is not in any file.
        assert!(!t.store.dir().exists());

        let a = Account {
            username: "me".into(),
            ..Account::default()
        };
        t.store.save_account(&a).unwrap();
        assert_eq!(t.store.account(), Some(a));
        t.store.sign_out().unwrap();
        assert_eq!(t.store.token(), Ok(None));
        assert_eq!(t.store.account(), None);
    }

    #[test]
    fn server_list_cache_is_verified_on_read() {
        let t = TempStore::new("list");
        assert!(t.store.server_list().is_none());
        let live = include_bytes!("../tests/data/servers.v6");
        t.store.save_server_list(live).unwrap();
        let (list, age) = t.store.server_list().unwrap();
        assert_eq!(list.regions.len(), 3);
        assert!(age < Duration::from_secs(60));

        let forged =
            String::from_utf8(live.to_vec())
                .unwrap()
                .replacen("168.100.253.3", "203.0.113.66", 1);
        std::fs::write(t.store.dir().join("servers.v6"), forged).unwrap();
        assert!(t.store.server_list().is_none());
    }

    #[test]
    fn import_checks_then_keeps_the_file_as_a_secret() {
        let t = TempStore::new("import");
        assert!(matches!(
            t.store.import("bad", "[Interface]\nPostUp = x\n"),
            Err(ImportError::Config(_))
        ));
        assert_eq!(t.store.imported(), Ok(None));
        assert_eq!(t.store.settings().mode, Mode::Account);

        let cfg = t.store.import("home", WG).unwrap();
        assert_eq!(cfg.peer.endpoint, "vpn.example.net:51820");
        assert_eq!(t.store.imported().unwrap().as_deref(), Some(WG));
        let s = t.store.settings();
        assert_eq!(
            (s.mode, s.imported_name.as_deref()),
            (Mode::Imported, Some("home"))
        );
        // The private key is in no file.
        let on_disk = std::fs::read_to_string(t.store.dir().join("settings.json")).unwrap();
        assert!(!on_disk.contains("yAnz5TF"));

        t.store.remove_imported().unwrap();
        assert_eq!(t.store.imported(), Ok(None));
        assert_eq!(t.store.settings().mode, Mode::Account);
    }

    #[test]
    fn status_file() {
        let t = TempStore::new("status");
        assert_eq!(t.store.status_json(), None);
        t.store
            .save_status_json(r#"{"state":"connected"}"#)
            .unwrap();
        assert_eq!(
            t.store.status_json().as_deref(),
            Some(r#"{"state":"connected"}"#)
        );
    }
}
