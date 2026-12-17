//! The app's state, and what the user can do to it.
//!
//! Everything slow (the API, measuring latency) runs on a thread of its own
//! and comes back through the [`AppHandle`]; the handlers themselves only
//! change the state and ask.

use crate::i18n::{t, tf};
use crate::vpn::{InstalledApp, VpnControl};
use kynvpn_core::connect;
use kynvpn_core::store::Mode;
use kynvpn_core::{
    Account, Api, ApiError, Region, Server, Settings, Store, VpnError, VpnState, VpnStatus,
};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use stipple::prelude::*;

/// What the app works with, shared with its background threads.
pub struct Services {
    pub store: Store,
    pub api: Api,
    pub vpn: Arc<dyn VpnControl>,
    /// How long a server takes to answer ([`connect::tcp_probe`]).
    pub probe: fn(&Server) -> Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Locations,
    Settings,
    Account,
    SplitTunnel,
    Import,
}

pub struct State {
    pub svc: Arc<Services>,
    pub nav: NavStack<Page>,
    pub toasts: Toasts,

    /// Whether there is an account token (the token itself stays in the
    /// secure store).
    pub signed_in: bool,
    pub account: Option<Account>,
    pub settings: Settings,
    pub has_import: bool,
    pub status: VpnStatus,
    /// Seconds since the epoch, kept current while the app is in front, for
    /// the connection's duration.
    pub now: u64,

    pub regions: Vec<Region>,
    /// Each region's latency, once measured; `None` inside means it didn't
    /// answer.
    pub latency: HashMap<String, Option<Duration>>,
    pub loading_regions: bool,

    pub username: TextInput,
    pub password: PasswordField,
    pub signing_in: bool,
    pub sign_in_error: Option<String>,
    /// The sign-in screen is showing the WireGuard import instead.
    pub import_instead: bool,

    pub dns: TextInput,
    pub dns_error: bool,
    pub import_text: TextInput,
    pub import_error: Option<String>,
    pub apps: Option<Vec<InstalledApp>>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl State {
    pub fn new(svc: Arc<Services>) -> Self {
        let store = &svc.store;
        let settings = store.settings();
        let dns = settings
            .custom_dns
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            nav: NavStack::new(Page::Home),
            toasts: Toasts::new(),
            signed_in: matches!(store.token(), Ok(Some(_))),
            account: store.account(),
            has_import: matches!(store.imported(), Ok(Some(_))),
            status: svc.vpn.status(),
            now: now(),
            regions: store
                .server_list()
                .map(|(l, _)| l.regions)
                .unwrap_or_default(),
            latency: HashMap::new(),
            loading_regions: false,
            username: TextInput::new(),
            password: PasswordField::new().reveal_button(true),
            signing_in: false,
            sign_in_error: None,
            import_instead: false,
            dns: TextInput::from_text(dns),
            dns_error: false,
            import_text: TextInput::new(),
            import_error: None,
            apps: None,
            settings,
            svc,
        }
    }

    /// Nothing to connect with until the user signs in.
    pub fn needs_sign_in(&self) -> bool {
        self.settings.mode == Mode::Account && !self.signed_in
    }

    /// The region the settings name, if it is (still) in the list.
    pub fn chosen_region(&self) -> Option<&Region> {
        let id = self.settings.location.as_deref()?;
        self.regions.iter().find(|r| r.id == id)
    }

    fn toast(&mut self, handle: &AppHandle<State>, message: String, kind: ToastKind) {
        let id = self.toasts.push(message, kind);
        self.toasts
            .dismiss_after(id, Duration::from_secs(4), handle, |s: &mut State| {
                &mut s.toasts
            });
    }

    // ---- Account -----------------------------------------------------------

    pub fn sign_in(&mut self, handle: &AppHandle<State>) {
        if self.signing_in {
            return;
        }
        let username = self.username.text().trim().to_string();
        let password = self.password.text().to_string();
        if username.is_empty() || password.is_empty() {
            self.sign_in_error = Some(t("signin.error.empty"));
            return;
        }
        self.sign_in_with(handle, move |svc| svc.api.login(&username, &password));
    }

    /// Sign in with the backend's test token.
    #[cfg(feature = "test-token")]
    pub fn sign_in_with_test_token(&mut self, handle: &AppHandle<State>) {
        use kynvpn_core::http::{Https, Request, Transport};
        const URL: &str = "https://ws.atonline.com/_special/rest/Network/VPN/Token:test";
        if self.signing_in {
            return;
        }
        self.sign_in_with(handle, |_| {
            let resp = Https.send(&Request::get(URL))?;
            let answer: serde_json::Value = serde_json::from_slice(&resp.body)
                .map_err(|e| ApiError::Protocol(e.to_string()))?;
            answer["data"]["token"]
                .as_str()
                .map(kynvpn_core::Token::new)
                .ok_or_else(|| ApiError::Protocol("no test token".into()))
        });
    }

    /// Get a token with `get` on a thread of its own, and sign in with it.
    fn sign_in_with(
        &mut self,
        handle: &AppHandle<State>,
        get: impl FnOnce(&Services) -> Result<kynvpn_core::Token, ApiError> + Send + 'static,
    ) {
        self.signing_in = true;
        self.sign_in_error = None;
        let (svc, handle) = (self.svc.clone(), handle.clone());
        std::thread::spawn(move || {
            let result = get(&svc).and_then(|token| {
                svc.store.set_token(&token).map_err(ApiError::Protocol)?;
                // Best effort: the account screen can load it later.
                let account = svc.api.account(&token).ok();
                if let Some(a) = &account {
                    let _ = svc.store.save_account(a);
                }
                Ok(account)
            });
            let again = handle.clone();
            handle.update(move |s| {
                s.signing_in = false;
                match result {
                    Ok(account) => {
                        s.password.clear();
                        s.signed_in = true;
                        s.account = account;
                        s.import_instead = false;
                        s.refresh(&again);
                    }
                    Err(ApiError::Unauthorized) => {
                        s.sign_in_error = Some(t("signin.error.credentials"));
                    }
                    Err(e) if e.is_transient() => {
                        s.sign_in_error = Some(t("signin.error.network"));
                    }
                    Err(e) => {
                        s.sign_in_error =
                            Some(tf("signin.error.other", &[("detail", &e.to_string())]));
                    }
                }
            });
        });
    }

    pub fn sign_out(&mut self) {
        if self.settings.mode == Mode::Account {
            self.svc.vpn.disconnect();
        }
        let svc = self.svc.clone();
        // Tell the server too, so the token is worth nothing from here on.
        let token = svc.store.token().ok().flatten();
        let _ = svc.store.sign_out();
        if let Some(token) = token {
            std::thread::spawn(move || {
                let _ = svc.api.logout(&token);
            });
        }
        self.signed_in = false;
        self.account = None;
        self.sign_in_error = None;
        self.nav.pop_to_root();
    }

    /// The server no longer takes our token.
    fn signed_out_by_server(&mut self) {
        if !self.signed_in {
            return;
        }
        let _ = self.svc.store.sign_out();
        self.signed_in = false;
        self.account = None;
        self.sign_in_error = Some(t("signin.expired"));
        self.nav.pop_to_root();
    }

    /// Fetch the account and the server list again, and measure the regions.
    pub fn refresh(&mut self, handle: &AppHandle<State>) {
        if !self.signed_in || self.loading_regions {
            return;
        }
        self.loading_regions = true;
        let (svc, handle) = (self.svc.clone(), handle.clone());
        std::thread::spawn(move || {
            let token = svc.store.token().ok().flatten();
            let account = token.as_ref().map(|t| svc.api.account(t));
            if let Some(Ok(a)) = &account {
                let _ = svc.store.save_account(a);
            }
            let list = match svc.api.server_list() {
                Ok((list, raw)) => {
                    let _ = svc.store.save_server_list(&raw);
                    Some(list)
                }
                // Keep what we have.
                Err(_) => svc.store.server_list().map(|(l, _)| l),
            };
            let regions = list.clone().map(|l| l.regions);
            handle.update(move |s| {
                match account {
                    Some(Ok(a)) => s.account = Some(a),
                    Some(Err(ApiError::Unauthorized)) => s.signed_out_by_server(),
                    _ => {}
                }
                if let Some(r) = regions {
                    s.regions = r;
                }
            });
            let times = list.map(|l| connect::measure(&l, &svc.probe));
            handle.update(move |s| {
                s.loading_regions = false;
                if let Some(times) = times {
                    s.latency = times.into_iter().collect();
                }
            });
        });
    }

    // ---- The tunnel --------------------------------------------------------

    pub fn toggle_vpn(&mut self) {
        if self.status.is_active() {
            self.svc.vpn.disconnect();
        } else {
            // Show it at once; the service's own status follows.
            self.status = VpnStatus {
                state: VpnState::Connecting,
                ..VpnStatus::default()
            };
            self.svc.vpn.connect();
        }
    }

    /// From the service, whenever its status changes.
    pub fn on_status(&mut self, status: VpnStatus) {
        let signed_out = status.state == VpnState::Failed
            && status.error == Some(VpnError::SignedOut)
            && self.settings.mode == Mode::Account;
        self.status = status;
        self.now = now();
        if signed_out {
            self.signed_out_by_server();
        }
    }

    /// Once a second while the app is in front: the clock and the counters.
    pub fn tick(&mut self) {
        self.now = now();
        if self.status.is_active() {
            let fresh = self.svc.vpn.status();
            // Only the counters: state changes come through `on_status`.
            if fresh.state == self.status.state {
                self.status.rx_bytes = fresh.rx_bytes;
                self.status.tx_bytes = fresh.tx_bytes;
            }
        }
    }

    fn save_settings(&mut self) {
        let _ = self.svc.store.save_settings(&self.settings);
        self.svc.vpn.settings_changed();
    }

    /// A change that only takes effect on a new connection.
    fn reconnect_if_active(&mut self, handle: &AppHandle<State>) {
        if self.status.is_active() {
            self.svc.vpn.connect();
            self.toast(handle, t("settings.reconnect"), ToastKind::Info);
        }
    }

    // ---- Settings ----------------------------------------------------------

    pub fn choose_location(&mut self, id: Option<String>, handle: &AppHandle<State>) {
        let changed = self.settings.location != id;
        self.settings.location = id;
        self.save_settings();
        self.nav.pop();
        if changed {
            self.reconnect_if_active(handle);
        }
    }

    pub fn toggle_favourite(&mut self, id: &str) {
        let f = &mut self.settings.favourites;
        match f.iter().position(|x| x == id) {
            Some(i) => {
                f.remove(i);
            }
            None => f.push(id.to_string()),
        }
        self.save_settings();
    }

    pub fn toggle_lan(&mut self, handle: &AppHandle<State>) {
        self.settings.allow_lan = !self.settings.allow_lan;
        self.save_settings();
        self.reconnect_if_active(handle);
    }

    pub fn toggle_kill_switch(&mut self) {
        self.settings.kill_switch = !self.settings.kill_switch;
        self.save_settings();
    }

    pub fn toggle_on_demand(&mut self) {
        self.settings.on_demand = !self.settings.on_demand;
        self.save_settings();
    }

    /// Take the DNS field's addresses (separated by commas or spaces).
    pub fn apply_dns(&mut self, handle: &AppHandle<State>) {
        let parsed: Result<Vec<IpAddr>, _> = self
            .dns
            .text()
            .split([',', ' ', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect();
        let Ok(servers) = parsed else {
            self.dns_error = true;
            return;
        };
        self.dns_error = false;
        if self.settings.custom_dns != servers {
            self.settings.custom_dns = servers;
            self.save_settings();
            self.toast(handle, t("settings.dns.saved"), ToastKind::Success);
            self.reconnect_if_active(handle);
        }
    }

    pub fn set_mode(&mut self, mode: Mode, handle: &AppHandle<State>) {
        if self.settings.mode == mode || (mode == Mode::Imported && !self.has_import) {
            return;
        }
        self.settings.mode = mode;
        self.save_settings();
        if self.needs_sign_in() {
            // Nothing to reconnect with.
            self.svc.vpn.disconnect();
            self.nav.pop_to_root();
        } else {
            self.reconnect_if_active(handle);
        }
    }

    pub fn toggle_excluded(&mut self, package: &str, handle: &AppHandle<State>) {
        let e = &mut self.settings.excluded_apps;
        match e.iter().position(|x| x == package) {
            Some(i) => {
                e.remove(i);
            }
            None => e.push(package.to_string()),
        }
        self.save_settings();
        self.reconnect_if_active(handle);
    }

    /// Open the page listing the apps, loading them the first time.
    pub fn open_split_tunnel(&mut self, handle: &AppHandle<State>) {
        self.nav.push(Page::SplitTunnel);
        if self.apps.is_some() {
            return;
        }
        let (svc, handle) = (self.svc.clone(), handle.clone());
        std::thread::spawn(move || {
            let apps = svc.vpn.installed_apps().unwrap_or_default();
            handle.update(move |s| s.apps = Some(apps));
        });
    }

    // ---- WireGuard files ----------------------------------------------------

    /// Import a configuration: the pasted text, or a file's.
    pub fn import(&mut self, name: &str, text: &str, handle: &AppHandle<State>) {
        match self.svc.store.import(name, text) {
            Ok(_) => {
                self.settings = self.svc.store.settings();
                self.has_import = true;
                self.import_error = None;
                self.import_text.clear();
                self.import_instead = false;
                self.svc.vpn.settings_changed();
                if *self.nav.top() == Page::Import {
                    self.nav.pop();
                }
                self.toast(handle, t("import.done"), ToastKind::Success);
                self.reconnect_if_active(handle);
            }
            Err(e) => {
                self.import_error = Some(tf("import.error", &[("detail", &e.to_string())]));
            }
        }
    }

    pub fn import_pasted(&mut self, handle: &AppHandle<State>) {
        let text = self.import_text.text().to_string();
        self.import(&t("import.name"), &text, handle);
    }

    /// A file from the picker; its name without the extension names it.
    pub fn import_file(&mut self, name: &str, bytes: &[u8], handle: &AppHandle<State>) {
        let Ok(text) = std::str::from_utf8(bytes) else {
            self.import_error = Some(t("import.error.read"));
            return;
        };
        let name = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        let name = if name.trim().is_empty() {
            t("import.name")
        } else {
            name.trim().to_string()
        };
        self.import(&name, text, handle);
    }

    pub fn remove_import(&mut self, handle: &AppHandle<State>) {
        if self.settings.mode == Mode::Imported {
            self.svc.vpn.disconnect();
        }
        let _ = self.svc.store.remove_imported();
        self.settings = self.svc.store.settings();
        self.has_import = false;
        self.svc.vpn.settings_changed();
        self.toast(handle, t("import.removed"), ToastKind::Info);
        if self.needs_sign_in() {
            self.nav.pop_to_root();
        }
    }
}

// ---- What things are called ---------------------------------------------------

/// The line under the power button.
pub fn status_title(status: &VpnStatus) -> String {
    let location = status.location.as_deref();
    match (status.state, location) {
        (VpnState::Disconnected, _) => t("status.disconnected"),
        (VpnState::Connecting, Some(l)) => tf("status.connecting.to", &[("location", l)]),
        (VpnState::Connecting, None) => t("status.connecting"),
        (VpnState::Connected, Some(l)) => tf("status.connected.to", &[("location", l)]),
        (VpnState::Connected, None) => t("status.connected"),
        (VpnState::Reconnecting, _) => t("status.reconnecting"),
        (VpnState::Failed, _) => t("status.failed"),
    }
}

/// A sentence for an error, as the user should read it.
pub fn error_text(error: &VpnError, state: VpnState) -> String {
    match error {
        VpnError::SignedOut => t("error.signed_out"),
        VpnError::NoConfig => t("error.no_config"),
        VpnError::BadConfig(d) => tf("error.bad_config", &[("detail", d)]),
        VpnError::NoServers => t("error.no_servers"),
        VpnError::PermissionDenied => t("error.permission"),
        VpnError::Network(_) if state == VpnState::Failed => t("error.network.final"),
        VpnError::Network(_) => t("error.network"),
        VpnError::Interface(d) => tf("error.interface", &[("detail", d)]),
    }
}

/// `1:02:03`, or `2:03` under an hour.
pub fn duration_text(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// `512 B`, `1.5 kB`, `23.4 MB`: decimal units, as phones show data use.
pub fn bytes_text(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    // 999.95 kB and up would print as "1000 kB": that is 1.0 MB.
    while value >= 999.5 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_sizes() {
        assert_eq!(duration_text(0), "0:00");
        assert_eq!(duration_text(125), "2:05");
        assert_eq!(duration_text(3723), "1:02:03");
        assert_eq!(duration_text(100 * 3600), "100:00:00");
        assert_eq!(bytes_text(0), "0 B");
        assert_eq!(bytes_text(999), "999 B");
        assert_eq!(bytes_text(999_600), "1.0 MB");
        assert_eq!(bytes_text(1000), "1.0 kB");
        assert_eq!(bytes_text(1_540), "1.5 kB");
        assert_eq!(bytes_text(23_400_000), "23.4 MB");
        assert_eq!(bytes_text(999_900_000), "1.0 GB");
        assert_eq!(bytes_text(150_000_000), "150 MB");
        assert_eq!(bytes_text(u64::MAX), "18446744 TB");
    }
}
