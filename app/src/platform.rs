//! Where the app keeps things on each platform.

use kynvpn_core::http::Https;
use kynvpn_core::store::Secrets;
use kynvpn_core::{Api, Store};
use std::path::PathBuf;
use std::sync::Arc;

/// The bundle id and the Android package.
pub const APP_ID: &str = "com.kynvpn.app";

/// The app group the iOS app and its Packet Tunnel extension share: the
/// container their files are in, and the keychain access group their
/// secrets are in (`ios.app-groups` in Cargo.toml).
pub const APP_GROUP: &str = "group.com.kynvpn.app";

/// The directory within the app's files that is ours.
const SUBDIR: &str = "kynvpn";

/// The platform's secure store: the Keychain, the Android Keystore.
struct OsSecrets;

impl OsSecrets {
    fn store() -> stipple::platform::SecureStore {
        // The extension has its own bundle id: both sides name the app's as
        // the service, and the app group as the keychain access group.
        let store = stipple::platform::secure_store().service(APP_ID);
        if cfg!(target_os = "ios") {
            store.access_group(APP_GROUP)
        } else {
            store
        }
    }
}

impl Secrets for OsSecrets {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        Self::store().get(key).map_err(|e| e.to_string())
    }
    fn set(&self, key: &str, value: &[u8]) -> Result<(), String> {
        Self::store().set(key, value).map_err(|e| e.to_string())
    }
    fn remove(&self, key: &str) -> Result<(), String> {
        Self::store().remove(key).map_err(|e| e.to_string())
    }
}

/// The directory the settings and caches are in, if the platform has one
/// for us yet.
fn files_dir() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    if let Some(dir) = crate::android::files_dir() {
        // What the service was told, when it started the process.
        return Some(dir);
    }
    if cfg!(target_os = "ios")
        && let Some(dir) = stipple::platform::shared_dir(APP_GROUP)
    {
        return Some(dir);
    }
    stipple::platform::dirs().ok().map(|d| d.data)
}

/// The store, on this platform.
pub fn store() -> Store {
    let dir = files_dir().unwrap_or_else(std::env::temp_dir).join(SUBDIR);
    if cfg!(any(target_os = "android", target_os = "ios")) {
        Store::new(dir, Arc::new(OsSecrets))
    } else {
        // The desktop preview signs in anew each run, rather than put a
        // token in the developer's login keychain.
        Store::new(dir, Arc::new(kynvpn_core::store::MemorySecrets::default()))
    }
}

/// The API, over HTTPS.
pub fn api() -> Api {
    Api::new(Arc::new(Https))
}

/// The font the app draws with: the system's, and behind it the system's
/// Arabic font, which Stipple doesn't find by itself (stipple#110). By its
/// name on Android and on Apple's systems; a family the system hasn't is
/// skipped. `None` where there is no system font at all (Stipple then does
/// without).
pub fn font() -> Option<stipple::render::Font> {
    use stipple::render::{Font, FontStyle};
    const SCRIPTS: [(char, &[&str]); 1] = [(
        'ع',
        &[
            "Noto Naskh Arabic UI",
            "Noto Naskh Arabic",
            // Apple's, under the names their files give.
            ".SF Arabic",
            ".Geeza Pro Interface",
            "Geeza Pro",
        ],
    )];
    let base = Font::system_default()?;
    let more: Vec<Font> = SCRIPTS
        .iter()
        .filter(|(letter, _)| !base.has_glyph(*letter))
        .filter_map(|(letter, families)| {
            families
                .iter()
                .filter_map(|name| Font::from_family(name, FontStyle::NORMAL).ok())
                .find(|font| font.has_glyph(*letter))
        })
        .collect();
    Some(if more.is_empty() {
        base
    } else {
        base.with_fallbacks(&more)
    })
}
