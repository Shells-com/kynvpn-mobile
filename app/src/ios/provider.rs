//! The Packet Tunnel extension: `PacketTunnelProvider`, a subclass of
//! `NEPacketTunnelProvider` made at run time, in a process of its own that
//! iOS starts when the VPN is turned on (from the app, from Settings, or on
//! demand) and ends when it is turned off.
//!
//! It is the iOS counterpart of Android's `KynVpnService`: it holds the
//! [`Session`], applies the tunnel's network settings, hands the session
//! the utun device, and tells it when the network changes. What to connect
//! to comes from the [`Store`](kynvpn_core::Store) in the app group's
//! container, as on Android.

use super::objc::{
    self, Id, NIL, OwnedBlock, Sel, autoreleasepool, block_id, class, nsarray, nsdata, nserror,
    nsnumber, nsstring, nsstrings, sel,
};
use crate::platform;
use kynvpn_core::{VpnState, VpnStatus};
use kynvpn_tunnel::{FdTun, Interface, Platform, Session, TunDevice};
use pktkit::IpPrefix;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The class `NSExtensionPrincipalClass` names (Cargo.toml).
const PRINCIPAL: &CStr = c"PacketTunnelProvider";

/// How long iOS is kept waiting for the tunnel to come up before it is told
/// it didn't (it would otherwise decide so itself, less politely).
const START_TIMEOUT: Duration = Duration::from_secs(45);
/// How long the system may take to apply the network settings.
const SETTINGS_TIMEOUT: Duration = Duration::from_secs(20);

/// The provider object, once iOS has started the tunnel through it.
static PROVIDER: AtomicUsize = AtomicUsize::new(0);
static SESSION: OnceLock<Session> = OnceLock::new();
/// `startTunnel`'s completion handler, until the tunnel is up or has failed.
static START_DONE: Mutex<Option<OwnedBlock>> = Mutex::new(None);
/// Where `setTunnelNetworkSettings`'s answer goes.
static SETTINGS_DONE: Mutex<Option<Sender<Option<String>>>> = Mutex::new(None);

fn provider() -> Id {
    PROVIDER.load(Ordering::Acquire) as Id
}

/// Answer `startTunnel`, once: `None` for "it is up".
fn finish_start(error: Option<&str>) {
    let done = START_DONE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(done) = done {
        autoreleasepool(|| done.call1(error.map_or(NIL, nserror)));
    }
}

// ---- The network settings ---------------------------------------------------------

/// `255.255.255.0` for 24.
fn netmask(bits: u8) -> String {
    let mask = u32::MAX.checked_shl(32 - bits.min(32) as u32).unwrap_or(0);
    Ipv4Addr::from(mask).to_string()
}

unsafe fn autoreleased(obj: Id) -> Id {
    unsafe { msg!(Id: obj, c"autorelease") }
}

/// `NEPacketTunnelNetworkSettings` for `iface` (autoreleased).
fn network_settings(iface: &Interface) -> Id {
    let v4 = |list: &[IpPrefix]| -> Vec<IpPrefix> {
        list.iter().copied().filter(|p| p.is_v4()).collect()
    };
    let v6 = |list: &[IpPrefix]| -> Vec<IpPrefix> {
        list.iter().copied().filter(|p| p.is_v6()).collect()
    };
    unsafe {
        let settings = autoreleased(msg!(
            Id: msg!(Id: class(c"NEPacketTunnelNetworkSettings"), c"alloc"),
            c"initWithTunnelRemoteAddress:",
            Id: nsstring(&iface.server.ip().to_string())
        ));

        let (addrs, routes) = (v4(&iface.addresses), v4(&iface.routes));
        if !addrs.is_empty() || !routes.is_empty() {
            let addresses: Vec<String> = addrs.iter().map(|a| a.addr().to_string()).collect();
            let masks: Vec<String> = addrs.iter().map(|a| netmask(a.bits())).collect();
            let ipv4 = autoreleased(msg!(
                Id: msg!(Id: class(c"NEIPv4Settings"), c"alloc"),
                c"initWithAddresses:subnetMasks:",
                Id: nsstrings(&addresses),
                Id: nsstrings(&masks)
            ));
            let included: Vec<Id> = routes
                .iter()
                .map(|r| {
                    if r.bits() == 0 {
                        msg!(Id: class(c"NEIPv4Route"), c"defaultRoute")
                    } else {
                        autoreleased(msg!(
                            Id: msg!(Id: class(c"NEIPv4Route"), c"alloc"),
                            c"initWithDestinationAddress:subnetMask:",
                            Id: nsstring(&r.addr().to_string()),
                            Id: nsstring(&netmask(r.bits()))
                        ))
                    }
                })
                .collect();
            msg!((): ipv4, c"setIncludedRoutes:", Id: nsarray(&included));
            msg!((): settings, c"setIPv4Settings:", Id: ipv4);
        }

        // Also with no IPv6 address of our own: the routes are what keeps
        // IPv6 from leaving beside the tunnel (the engine answers it with
        // "no route").
        let (addrs, routes) = (v6(&iface.addresses), v6(&iface.routes));
        if !addrs.is_empty() || !routes.is_empty() {
            let addresses: Vec<String> = addrs.iter().map(|a| a.addr().to_string()).collect();
            let lengths: Vec<Id> = addrs.iter().map(|a| nsnumber(a.bits() as i64)).collect();
            let ipv6 = autoreleased(msg!(
                Id: msg!(Id: class(c"NEIPv6Settings"), c"alloc"),
                c"initWithAddresses:networkPrefixLengths:",
                Id: nsstrings(&addresses),
                Id: nsarray(&lengths)
            ));
            let included: Vec<Id> = routes
                .iter()
                .map(|r| {
                    if r.bits() == 0 {
                        msg!(Id: class(c"NEIPv6Route"), c"defaultRoute")
                    } else {
                        autoreleased(msg!(
                            Id: msg!(Id: class(c"NEIPv6Route"), c"alloc"),
                            c"initWithDestinationAddress:networkPrefixLength:",
                            Id: nsstring(&r.addr().to_string()),
                            Id: nsnumber(r.bits() as i64)
                        ))
                    }
                })
                .collect();
            msg!((): ipv6, c"setIncludedRoutes:", Id: nsarray(&included));
            msg!((): settings, c"setIPv6Settings:", Id: ipv6);
        }

        if !iface.dns.is_empty() {
            let servers: Vec<String> = iface.dns.iter().map(IpAddr::to_string).collect();
            let dns = autoreleased(msg!(
                Id: msg!(Id: class(c"NEDNSSettings"), c"alloc"),
                c"initWithServers:",
                Id: nsstrings(&servers)
            ));
            // The empty domain matches every name: all lookups go to these
            // servers, through the tunnel.
            msg!((): dns, c"setMatchDomains:", Id: nsstrings(&[""]));
            msg!((): settings, c"setDNSSettings:", Id: dns);
        }
        msg!((): settings, c"setMTU:", Id: nsnumber(iface.mtu as i64));
        settings
    }
}

/// `^(NSError *error)` for `setTunnelNetworkSettings:completionHandler:`.
unsafe extern "C" fn settings_applied(_block: Id, error: Id) {
    let answer = (!error.is_null()).then(|| objc::error_text(error));
    let waiting = SETTINGS_DONE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(tx) = waiting {
        let _ = tx.send(answer);
    }
}
global_block!(SETTINGS_APPLIED: fn(Id, Id) = settings_applied);

// <sys/kern_control.h>, which the libc crate has for macOS only. The
// kernel's interface is the same on iOS.
#[repr(C)]
struct CtlInfo {
    ctl_id: u32,
    ctl_name: [c_char; 96],
}

#[repr(C)]
struct SockaddrCtl {
    sc_len: u8,
    sc_family: u8,
    ss_sysaddr: u16,
    sc_id: u32,
    sc_unit: u32,
    sc_reserved: [u32; 5],
}

/// `_IOWR('N', 3, struct ctl_info)`.
const CTLIOCGINFO: libc::c_ulong = 0xc064_4e03;
const AF_SYSTEM: u8 = 32;

/// The provider's utun device: the descriptor whose peer is the kernel's
/// utun control. `NEPacketTunnelProvider` doesn't hand it out, only a
/// packet-at-a-time `packetFlow`; this is how WireGuard's own iOS app finds
/// it too.
fn utun_fd() -> Option<RawFd> {
    let mut info = CtlInfo {
        ctl_id: 0,
        ctl_name: [0; 96],
    };
    for (dst, src) in info.ctl_name.iter_mut().zip(b"com.apple.net.utun_control") {
        *dst = *src as c_char;
    }
    for fd in 0..=1024 {
        let mut addr: SockaddrCtl = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<SockaddrCtl>() as libc::socklen_t;
        let peer = unsafe { libc::getpeername(fd, (&raw mut addr).cast(), &mut len) };
        if peer != 0 || addr.sc_family != AF_SYSTEM {
            continue;
        }
        if info.ctl_id == 0 && unsafe { libc::ioctl(fd, CTLIOCGINFO, &raw mut info) } != 0 {
            continue;
        }
        if addr.sc_id == info.ctl_id {
            return Some(fd);
        }
    }
    None
}

// ---- The session's platform ---------------------------------------------------------

struct Extension {
    store: kynvpn_core::Store,
}

impl Platform for Extension {
    fn establish(&self, iface: &Interface) -> Result<Arc<dyn TunDevice>, String> {
        let provider = provider();
        if provider.is_null() {
            return Err("no provider".into());
        }
        let (tx, rx) = channel();
        *SETTINGS_DONE.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        autoreleasepool(|| unsafe {
            msg!(
                (): provider,
                c"setTunnelNetworkSettings:completionHandler:",
                Id: network_settings(iface),
                Id: block_id(&SETTINGS_APPLIED)
            );
        });
        match rx.recv_timeout(SETTINGS_TIMEOUT) {
            Ok(None) => {}
            Ok(Some(error)) => return Err(error),
            Err(_) => return Err("the network settings were not applied in time".into()),
        }
        // Our own duplicate: the provider keeps its descriptor, and a new
        // tunnel replacing an old one each have theirs to close.
        let fd = utun_fd().ok_or("no tunnel device")?;
        let fd = unsafe { libc::dup(fd) };
        if fd < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let tun = FdTun::with_af_header(unsafe { OwnedFd::from_raw_fd(fd) })
            .map_err(|e| e.to_string())?;
        // The interface is there: as far as iOS is concerned, connected.
        finish_start(None);
        Ok(Arc::new(tun))
    }

    fn protect(&self, _: &UdpSocket) -> io::Result<()> {
        // A provider's own sockets don't go into its tunnel.
        Ok(())
    }

    fn status(&self, status: &VpnStatus) {
        // For the app, which is another process: what it shows, and why a
        // tunnel that is no longer there failed.
        let _ = self.store.save_status_json(&status.to_json());
        if status.state == VpnState::Failed {
            let text = format!("{:?}", status.error);
            if START_DONE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                finish_start(Some(&text));
            } else {
                // Started, then lost for good: have iOS take the tunnel down.
                let provider = provider();
                if !provider.is_null() {
                    autoreleasepool(|| unsafe {
                        msg!((): provider, c"cancelTunnelWithError:", Id: nserror(&text));
                    });
                }
            }
        }
    }
}

fn session() -> Option<&'static Session> {
    if let Some(s) = SESSION.get() {
        return Some(s);
    }
    let store = platform::store();
    let made = Session::new(
        store.clone(),
        platform::api(),
        Arc::new(Extension { store }),
    );
    match made {
        Ok(s) => Some(SESSION.get_or_init(|| s)),
        Err(e) => {
            objc::log(&format!("no session: {e}"));
            None
        }
    }
}

// ---- The network under the tunnel ---------------------------------------------------

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> *mut c_void;
    fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
    fn nw_path_monitor_set_update_handler(monitor: *mut c_void, handler: Id);
    fn nw_path_monitor_start(monitor: *mut c_void);
    fn nw_path_get_status(path: *mut c_void) -> c_int;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
}

/// `nw_path_status_satisfied`: there is a network to send on.
const PATH_SATISFIED: c_int = 1;
/// Whether the monitor has said where things stand, which is no change.
static PATH_KNOWN: AtomicBool = AtomicBool::new(false);

/// `^(nw_path_t path)`: the path changed.
unsafe extern "C" fn path_changed(_block: Id, path: *mut c_void) {
    let online = unsafe { nw_path_get_status(path) } == PATH_SATISFIED;
    // The first report is the state of things when the watch began.
    if !PATH_KNOWN.swap(true, Ordering::AcqRel) && online {
        return;
    }
    if let Some(session) = SESSION.get() {
        session.network_changed(online);
    }
}
global_block!(PATH_CHANGED: fn(Id, *mut c_void) = path_changed);

fn watch_network() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    unsafe {
        let monitor = nw_path_monitor_create();
        if monitor.is_null() {
            return;
        }
        let queue = dispatch_queue_create(c"com.kynvpn.app.path".as_ptr(), std::ptr::null());
        nw_path_monitor_set_queue(monitor, queue);
        nw_path_monitor_set_update_handler(monitor, block_id(&PATH_CHANGED));
        // Kept for the life of the process.
        nw_path_monitor_start(monitor);
    }
}

// ---- The provider's methods ------------------------------------------------------------

/// `-startTunnelWithOptions:completionHandler:`.
unsafe extern "C" fn start_tunnel(this: Id, _cmd: Sel, _options: Id, completion: Id) {
    PROVIDER.store(objc::retain(this) as usize, Ordering::Release);
    kynvpn_tunnel::set_logger(objc::log);
    // A start still waiting for its answer is answered by this one's.
    drop(
        START_DONE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(OwnedBlock::copy(completion).unwrap_or_else(unreachable_block)),
    );
    let Some(session) = session() else {
        return finish_start(Some("the tunnel couldn't be started"));
    };
    watch_network();
    session.connect();
    // Without a network, say, the session would try for ever; iOS shouldn't
    // be kept waiting that long for "connected".
    let _ = std::thread::Builder::new()
        .name("kyn-start".into())
        .spawn(|| {
            std::thread::sleep(START_TIMEOUT);
            if START_DONE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
            {
                if let Some(s) = SESSION.get() {
                    s.disconnect();
                }
                finish_start(Some("the VPN server couldn't be reached"));
            }
        });
}

/// A start handler is never nil; if it were, there'd be no one to answer.
fn unreachable_block() -> OwnedBlock {
    // A block that does nothing when called.
    unsafe extern "C" fn nothing(_block: Id, _error: Id) {}
    global_block!(NOTHING: fn(Id, Id) = nothing);
    OwnedBlock::copy(block_id(&NOTHING)).expect("a global block copies to itself")
}

/// `-stopTunnelWithReason:completionHandler:`.
unsafe extern "C" fn stop_tunnel(_this: Id, _cmd: Sel, _reason: isize, completion: Id) {
    if let Some(session) = SESSION.get() {
        // Down when it returns.
        session.disconnect();
    }
    finish_start(Some("stopped"));
    if let Some(done) = OwnedBlock::copy(completion) {
        done.call0();
    }
}

/// The app's message asking the running tunnel to start over with the
/// settings as they are now (another location, say).
pub const MESSAGE_RECONNECT: &[u8] = b"reconnect";

/// `-handleAppMessage:completionHandler:`: any message is "how are things?",
/// answered with the status as JSON (the traffic counters as they are now);
/// [`MESSAGE_RECONNECT`] first starts the tunnel over.
unsafe extern "C" fn handle_app_message(_this: Id, _cmd: Sel, message: Id, completion: Id) {
    if objc::data(message) == MESSAGE_RECONNECT
        && let Some(session) = SESSION.get()
    {
        session.connect();
    }
    let Some(done) = OwnedBlock::copy(completion) else {
        return;
    };
    let status = SESSION
        .get()
        .map_or_else(VpnStatus::disconnected, Session::status);
    done.call1(nsdata(status.to_json().as_bytes()));
}

/// `PacketTunnelProvider : NEPacketTunnelProvider`, registered once. Null if
/// NetworkExtension has no such superclass.
fn register() -> Id {
    let existing = class(PRINCIPAL);
    if !existing.is_null() {
        return existing;
    }
    unsafe {
        let base = class(c"NEPacketTunnelProvider");
        if base.is_null() {
            return NIL;
        }
        let cls = objc::objc_allocateClassPair(base, PRINCIPAL.as_ptr(), 0);
        if cls.is_null() {
            return NIL;
        }
        // The type strings: v void, @ object, : selector, @? block, q NSInteger.
        let start: unsafe extern "C" fn(Id, Sel, Id, Id) = start_tunnel;
        objc::class_addMethod(
            cls,
            sel(c"startTunnelWithOptions:completionHandler:"),
            start as *const c_void,
            c"v@:@@?".as_ptr(),
        );
        let stop: unsafe extern "C" fn(Id, Sel, isize, Id) = stop_tunnel;
        objc::class_addMethod(
            cls,
            sel(c"stopTunnelWithReason:completionHandler:"),
            stop as *const c_void,
            c"v@:q@?".as_ptr(),
        );
        let message: unsafe extern "C" fn(Id, Sel, Id, Id) = handle_app_message;
        objc::class_addMethod(
            cls,
            sel(c"handleAppMessage:completionHandler:"),
            message as *const c_void,
            c"v@:@@?".as_ptr(),
        );
        objc::objc_registerClassPair(cls);
        cls
    }
}

/// The extension's `main`.
pub fn main() {
    if std::env::var_os("KYNVPN_TUNNEL_SELFTEST").is_some() {
        return selftest();
    }
    if register().is_null() {
        objc::log("no NEPacketTunnelProvider to subclass");
        std::process::exit(1);
    }
    let Err(e) = stipple::platform::extension_main();
    objc::log(&format!("NSExtensionMain: {e}"));
    std::process::exit(1);
}

/// What can be checked without iOS starting a tunnel (which only a device
/// does): the class registers and answers its selectors, the network
/// settings are built by messages the classes understand, and the shared
/// container is there. Run in the simulator with `KYNVPN_TUNNEL_SELFTEST`
/// set; it prints one line per check.
fn selftest() {
    autoreleasepool(|| unsafe {
        let cls = register();
        let base = class(c"NEPacketTunnelProvider");
        let is_sub = !cls.is_null() && msg!(bool: cls, c"isSubclassOfClass:", Id: base);
        println!("tunnel: principal class registered={is_sub}");
        for name in [
            c"startTunnelWithOptions:completionHandler:",
            c"stopTunnelWithReason:completionHandler:",
            c"handleAppMessage:completionHandler:",
            c"setTunnelNetworkSettings:completionHandler:",
            c"cancelTunnelWithError:",
        ] {
            let responds =
                !cls.is_null() && msg!(bool: cls, c"instancesRespondToSelector:", Sel: sel(name));
            println!("tunnel: responds to {}={responds}", name.to_string_lossy());
        }

        let iface = Interface {
            name: "Test".into(),
            addresses: vec!["10.8.28.77/32".parse().expect("a prefix")],
            routes: kynvpn_core::routes::full_tunnel(true, &["10.0.0.243".parse().expect("ip")]),
            dns: vec!["10.0.0.243".parse().expect("ip")],
            mtu: 1280,
            server: "168.100.253.3:11908".parse().expect("an address"),
            excluded_apps: Vec::new(),
        };
        let settings = network_settings(&iface);
        let v4 = msg!(Id: settings, c"IPv4Settings");
        let v6 = msg!(Id: settings, c"IPv6Settings");
        println!(
            "tunnel: settings remote={} mtu={} v4 addresses={} routes={} v6 routes={} dns={}",
            objc::string(msg!(Id: settings, c"tunnelRemoteAddress")),
            msg!(i64: msg!(Id: settings, c"MTU"), c"longLongValue"),
            msg!(usize: msg!(Id: v4, c"addresses"), c"count"),
            msg!(usize: msg!(Id: v4, c"includedRoutes"), c"count"),
            msg!(usize: msg!(Id: v6, c"includedRoutes"), c"count"),
            msg!(usize: msg!(Id: msg!(Id: settings, c"DNSSettings"), c"servers"), c"count"),
        );
        println!(
            "tunnel: netmasks {} {} {}",
            netmask(0),
            netmask(12),
            netmask(32)
        );
        println!(
            "tunnel: shared container={}",
            stipple::platform::shared_dir(platform::APP_GROUP).is_some()
        );
        println!("tunnel: utun (none outside a tunnel)={:?}", utun_fd());
        println!("tunnel: selftest done");
    });
}
