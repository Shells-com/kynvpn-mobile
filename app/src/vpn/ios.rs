//! The UI's side of the iOS Packet Tunnel extension.
//!
//! iOS runs the tunnel in the extension (`ios/provider.rs`), a process the
//! app neither starts nor stops itself: it keeps a VPN configuration in the
//! system's preferences (`NETunnelProviderManager`) and asks the system to
//! start or stop that. The first save shows the system's "Add VPN
//! Configurations" prompt.
//!
//! What the extension is doing comes back three ways: the system's own
//! coarse status (`NEVPNStatus`), the status file the extension writes in
//! the shared container (with the reason when it failed), and its answer to
//! a message while it runs (the same status, with the traffic counters).

use super::{Observer, VpnControl};
use crate::ios::TUNNEL_BUNDLE_ID;
use crate::ios::objc::{
    self, Id, NEVPNStatusDidChangeNotification, NIL, block_id, class, nsarray, nsdata, nsstring,
};
use kynvpn_core::{Store, VpnError, VpnState, VpnStatus};
use std::sync::{Arc, Mutex, MutexGuard};

/// `NEVPNStatus`.
const NE_CONNECTING: isize = 2;
const NE_CONNECTED: isize = 3;
const NE_REASSERTING: isize = 4;
/// `NEVPNErrorConfigurationReadWriteFailed`: what a save fails with when
/// the user answers "Don't Allow".
const NE_ERROR_READ_WRITE: isize = 5;

/// What to do with the configuration once it is loaded or saved.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Nothing,
    /// Save it as the settings have it, then start the tunnel.
    Connect,
    /// Stop the tunnel (after turning on-demand off, which would restart it).
    Disconnect,
    /// Save it as the settings have it.
    Apply,
}

struct Shared {
    store: Store,
    /// The `NETunnelProviderManager`, retained; 0 before it is loaded.
    manager: usize,
    observer: Option<Arc<Observer>>,
    pending: Pending,
    /// A status of the app's own while the system has none to give: asking
    /// for permission, or refused.
    local: Option<VpnStatus>,
    /// The extension's last answer, with its counters.
    live: Option<VpnStatus>,
    /// A question to the extension is on its way.
    asking: bool,
    watching: bool,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

fn shared() -> MutexGuard<'static, Option<Shared>> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

fn manager() -> Id {
    shared().as_ref().map_or(0, |s| s.manager) as Id
}

/// The system's status for the tunnel (0, invalid, without a configuration).
fn ne_status(manager: Id) -> isize {
    if manager.is_null() {
        return 0;
    }
    unsafe { msg!(isize: msg!(Id: manager, c"connection"), c"status") }
}

fn ne_active(status: isize) -> bool {
    matches!(status, NE_CONNECTING | NE_CONNECTED | NE_REASSERTING)
}

/// The status to show, from everything known.
fn current() -> VpnStatus {
    let (manager, local, live, file) = {
        let guard = shared();
        let Some(s) = guard.as_ref() else {
            return VpnStatus::disconnected();
        };
        let file = s.store.status_json().and_then(|j| VpnStatus::from_json(&j));
        (s.manager as Id, s.local.clone(), s.live.clone(), file)
    };
    if ne_active(ne_status(manager)) {
        // The extension knows best; until it has said anything, the system
        // says it is on its way.
        return live
            .or(file)
            .filter(VpnStatus::is_active)
            .unwrap_or(VpnStatus {
                state: VpnState::Connecting,
                ..VpnStatus::default()
            });
    }
    // Not running: the app's own word (asking, refused), else why the
    // extension gave up, else nothing.
    local
        .or(file.filter(|f| f.state == VpnState::Failed))
        .unwrap_or_else(VpnStatus::disconnected)
}

/// Tell the UI the status as it is now.
fn publish() {
    let observer = shared().as_ref().and_then(|s| s.observer.clone());
    if let Some(o) = observer {
        o(current());
    }
}

fn set_local(status: Option<VpnStatus>) {
    if let Some(s) = shared().as_mut() {
        s.local = status;
        s.pending = Pending::Nothing;
    }
    publish();
}

fn fail(error: VpnError) {
    set_local(Some(VpnStatus::failed(error)));
}

// ---- The configuration ------------------------------------------------------------------

/// Whether `manager` is the configuration of our extension.
fn is_ours(manager: Id) -> bool {
    unsafe {
        let proto = msg!(Id: manager, c"protocolConfiguration");
        if proto.is_null()
            || !msg!(bool: proto, c"isKindOfClass:", Id: class(c"NETunnelProviderProtocol"))
        {
            return false;
        }
        objc::string(msg!(Id: proto, c"providerBundleIdentifier")) == TUNNEL_BUNDLE_ID
    }
}

/// Write the settings that live in the system's configuration into `manager`.
fn configure(manager: Id, store: &Store) {
    let settings = store.settings();
    unsafe {
        let proto = msg!(Id: msg!(Id: class(c"NETunnelProviderProtocol"), c"alloc"), c"init");
        msg!((): proto, c"setProviderBundleIdentifier:", Id: nsstring(TUNNEL_BUNDLE_ID));
        // What Settings shows under the configuration's name.
        msg!((): proto, c"setServerAddress:", Id: nsstring("Kyn VPN"));
        // The kill switch: everything through the tunnel, nothing without.
        msg!((): proto, c"setIncludeAllNetworks:", bool: settings.kill_switch);
        msg!((): proto, c"setExcludeLocalNetworks:", bool: settings.allow_lan);
        msg!((): manager, c"setProtocolConfiguration:", Id: proto);
        objc::release(proto);

        msg!((): manager, c"setLocalizedDescription:", Id: nsstring("Kyn VPN"));
        msg!((): manager, c"setEnabled:", bool: true);
        // Connect whenever there is a network, when the user asked for it.
        let rule = msg!(Id: msg!(Id: class(c"NEOnDemandRuleConnect"), c"alloc"), c"init");
        msg!((): manager, c"setOnDemandRules:", Id: nsarray(&[rule]));
        objc::release(rule);
        msg!((): manager, c"setOnDemandEnabled:", bool: settings.on_demand);
    }
}

fn load() {
    unsafe {
        msg!(
            (): class(c"NETunnelProviderManager"),
            c"loadAllFromPreferencesWithCompletionHandler:",
            Id: block_id(&LOADED)
        );
    }
}

fn save(manager: Id) {
    unsafe {
        msg!(
            (): manager,
            c"saveToPreferencesWithCompletionHandler:",
            Id: block_id(&SAVED)
        );
    }
}

fn start(manager: Id) {
    let mut error: Id = NIL;
    let started = unsafe {
        msg!(
            bool: msg!(Id: manager, c"connection"),
            c"startVPNTunnelAndReturnError:",
            *mut Id: &mut error
        )
    };
    if started {
        if let Some(s) = shared().as_mut() {
            s.pending = Pending::Nothing;
            s.local = None;
        }
        publish();
    } else {
        fail(VpnError::Interface(objc::error_text(error)));
    }
}

fn stop(manager: Id) {
    unsafe { msg!((): msg!(Id: manager, c"connection"), c"stopVPNTunnel") };
    if let Some(s) = shared().as_mut() {
        s.pending = Pending::Nothing;
    }
}

/// Carry out what is pending, with the configuration in hand.
fn proceed(manager: Id) {
    let Some((pending, store)) = shared().as_ref().map(|s| (s.pending, s.store.clone())) else {
        return;
    };
    match pending {
        Pending::Nothing => publish(),
        Pending::Connect | Pending::Apply => {
            configure(manager, &store);
            save(manager);
        }
        Pending::Disconnect => {
            let on_demand = unsafe { msg!(bool: manager, c"isOnDemandEnabled") };
            if on_demand {
                // Or iOS starts it again the moment it stops.
                unsafe { msg!((): manager, c"setOnDemandEnabled:", bool: false) };
                save(manager);
            } else {
                stop(manager);
            }
        }
    }
}

/// `^(NSArray<NETunnelProviderManager *> *managers, NSError *error)`.
unsafe extern "C" fn loaded(_block: Id, managers: Id, error: Id) {
    let pending = shared().as_ref().map_or(Pending::Nothing, |s| s.pending);
    if !error.is_null() {
        if pending == Pending::Connect {
            fail(VpnError::Interface(objc::error_text(error)));
        }
        return;
    }
    let mut found = NIL;
    unsafe {
        let count = if managers.is_null() {
            0
        } else {
            msg!(usize: managers, c"count")
        };
        for i in 0..count {
            let m = msg!(Id: managers, c"objectAtIndex:", usize: i);
            if is_ours(m) {
                found = objc::retain(m);
                break;
            }
        }
        if found.is_null() && matches!(pending, Pending::Connect | Pending::Apply) {
            // None yet: this one becomes it when saved.
            found = msg!(Id: msg!(Id: class(c"NETunnelProviderManager"), c"alloc"), c"init");
        }
    }
    let watch = {
        let mut guard = shared();
        let Some(s) = guard.as_mut() else { return };
        objc::release(std::mem::replace(&mut s.manager, found as usize) as Id);
        !std::mem::replace(&mut s.watching, true)
    };
    if watch {
        unsafe {
            let center = msg!(Id: class(c"NSNotificationCenter"), c"defaultCenter");
            let main = msg!(Id: class(c"NSOperationQueue"), c"mainQueue");
            // Kept for the life of the app.
            msg!(
                Id: center,
                c"addObserverForName:object:queue:usingBlock:",
                Id: NEVPNStatusDidChangeNotification,
                Id: NIL,
                Id: main,
                Id: block_id(&STATUS_CHANGED)
            );
        }
    }
    if found.is_null() {
        // Nothing to stop, nothing to show.
        if let Some(s) = shared().as_mut() {
            s.pending = Pending::Nothing;
        }
        return publish();
    }
    proceed(found);
}
global_block!(LOADED: fn(Id, Id, Id) = loaded);

/// `^(NSError *error)` for `saveToPreferencesWithCompletionHandler:`.
unsafe extern "C" fn saved(_block: Id, error: Id) {
    let pending = shared().as_ref().map_or(Pending::Nothing, |s| s.pending);
    let manager = manager();
    if !error.is_null() {
        let refused = unsafe { msg!(isize: error, c"code") } == NE_ERROR_READ_WRITE;
        return match pending {
            Pending::Connect if refused => fail(VpnError::PermissionDenied),
            Pending::Connect => fail(VpnError::Interface(objc::error_text(error))),
            _ => {
                if let Some(s) = shared().as_mut() {
                    s.pending = Pending::Nothing;
                }
            }
        };
    }
    if manager.is_null() {
        return;
    }
    match pending {
        // A configuration just saved has to be loaded again before it can
        // start a tunnel.
        Pending::Connect => unsafe {
            msg!(
                (): manager,
                c"loadFromPreferencesWithCompletionHandler:",
                Id: block_id(&RELOADED)
            );
        },
        Pending::Disconnect => stop(manager),
        Pending::Apply | Pending::Nothing => {
            if let Some(s) = shared().as_mut() {
                s.pending = Pending::Nothing;
            }
        }
    }
}
global_block!(SAVED: fn(Id, Id) = saved);

/// `^(NSError *error)` for `loadFromPreferencesWithCompletionHandler:`.
unsafe extern "C" fn reloaded(_block: Id, error: Id) {
    if !error.is_null() {
        return fail(VpnError::Interface(objc::error_text(error)));
    }
    let manager = manager();
    if !manager.is_null() {
        start(manager);
    }
}
global_block!(RELOADED: fn(Id, Id) = reloaded);

/// `^(NSNotification *note)`: the system's status for a VPN changed.
unsafe extern "C" fn status_changed(_block: Id, _note: Id) {
    let active = ne_active(ne_status(manager()));
    if let Some(s) = shared().as_mut() {
        if active {
            // The system has taken over from our "asking".
            s.local = None;
        } else {
            s.live = None;
        }
    }
    publish();
}
global_block!(STATUS_CHANGED: fn(Id, Id) = status_changed);

// ---- Talking to the running extension ----------------------------------------------------

/// `^(NSData *response)`: the extension's status.
unsafe extern "C" fn answered(_block: Id, response: Id) {
    let status = String::from_utf8(objc::data(response))
        .ok()
        .and_then(|j| VpnStatus::from_json(&j));
    if let Some(s) = shared().as_mut() {
        s.asking = false;
        if status.is_some() {
            s.live = status;
        }
    }
    publish();
}
global_block!(ANSWERED: fn(Id, Id) = answered);

/// Send the running extension `message`; its answer is its status.
fn ask(manager: Id, message: &[u8]) {
    {
        let mut guard = shared();
        let Some(s) = guard.as_mut() else { return };
        if std::mem::replace(&mut s.asking, true) {
            return;
        }
    }
    let mut error: Id = NIL;
    let sent = unsafe {
        msg!(
            bool: msg!(Id: manager, c"connection"),
            c"sendProviderMessage:returnError:responseHandler:",
            Id: nsdata(message),
            *mut Id: &mut error,
            Id: block_id(&ANSWERED)
        )
    };
    if !sent && let Some(s) = shared().as_mut() {
        s.asking = false;
    }
}

pub struct IosVpn;

impl IosVpn {
    /// On the main thread, before the app runs.
    pub fn new(store: Store) -> Self {
        *shared() = Some(Shared {
            store,
            manager: 0,
            observer: None,
            pending: Pending::Nothing,
            local: None,
            live: None,
            asking: false,
            watching: false,
        });
        // Is there a configuration, and is its tunnel up (started on
        // demand, or left running when the app was closed)?
        load();
        Self
    }
}

impl VpnControl for IosVpn {
    fn connect(&self) {
        let manager = manager();
        if ne_active(ne_status(manager)) {
            // Running: have it start over with the settings as they are.
            if let Some(s) = shared().as_mut() {
                s.asking = false;
            }
            return ask(manager, crate::ios::provider::MESSAGE_RECONNECT);
        }
        {
            let mut guard = shared();
            let Some(s) = guard.as_mut() else { return };
            s.pending = Pending::Connect;
            s.live = None;
            s.local = Some(VpnStatus {
                state: VpnState::Connecting,
                ..VpnStatus::default()
            });
            // What the last attempt left there is about that attempt.
            let _ = s
                .store
                .save_status_json(&VpnStatus::disconnected().to_json());
        }
        publish();
        if manager.is_null() {
            load();
        } else {
            proceed(manager);
        }
    }

    fn disconnect(&self) {
        let manager = manager();
        {
            let mut guard = shared();
            let Some(s) = guard.as_mut() else { return };
            s.pending = Pending::Disconnect;
            s.local = None;
            s.live = None;
            let _ = s
                .store
                .save_status_json(&VpnStatus::disconnected().to_json());
        }
        if manager.is_null() {
            load();
        } else {
            proceed(manager);
        }
        publish();
    }

    fn status(&self) -> VpnStatus {
        let manager = manager();
        if ne_active(ne_status(manager)) {
            // Its answer, with the counters, comes to the observer.
            ask(manager, b"status");
        }
        current()
    }

    fn observe(&self, observer: Observer) {
        if let Some(s) = shared().as_mut() {
            s.observer = Some(Arc::new(observer));
        }
    }

    fn settings_changed(&self) {
        let manager = manager();
        // Without a configuration there is nothing to change yet: the next
        // connect writes it.
        if manager.is_null() {
            return;
        }
        let idle = match shared().as_mut() {
            Some(s) if s.pending == Pending::Nothing => {
                s.pending = Pending::Apply;
                true
            }
            _ => false,
        };
        if idle {
            proceed(manager);
        }
    }
}
