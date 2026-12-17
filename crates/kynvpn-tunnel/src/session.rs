//! The VPN service's brain, the same on Android and iOS: bring the tunnel
//! up from the stored settings, keep it up, and say what state it is in.
//!
//! The platform's service (Android's `VpnService`, iOS's Packet Tunnel
//! provider) starts a [`Session`] and implements [`Platform`] for the three
//! things only it can do: configure the OS's tunnel interface, keep our UDP
//! socket out of the tunnel, and show the status.
//!
//! A session never gives up on a network problem; it waits (for the network
//! to come back, when there is none) and tries again. It stops on what only
//! the user can fix: signed out, nothing to connect with, the OS refusing
//! the interface. While it reconnects, the old tunnel stays in place with
//! nothing going through it, so traffic waits rather than leaving outside
//! the VPN.

use crate::{TunDevice, Tunnel, TunnelEvent, bind_socket_for, resolve_endpoint};
use kynvpn_core::connect::{self, Prepared};
use kynvpn_core::store::Mode;
use kynvpn_core::{Api, Store, VpnError, VpnState, VpnStatus};
use pktkit::IpPrefix;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What the OS's tunnel interface is configured with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// The session's name, shown by the OS ("Frankfurt").
    pub name: String,
    pub addresses: Vec<IpPrefix>,
    /// What goes into the tunnel.
    pub routes: Vec<IpPrefix>,
    pub dns: Vec<IpAddr>,
    pub mtu: u16,
    /// The server, which iOS wants to know (`tunnelRemoteAddress`).
    pub server: SocketAddr,
    /// Android: packages that stay out of the tunnel.
    pub excluded_apps: Vec<String>,
}

impl Interface {
    /// For the platform side that isn't Rust (the Android service).
    pub fn to_json(&self) -> String {
        let prefixes = |l: &[IpPrefix]| -> Vec<serde_json::Value> {
            l.iter()
                .map(|p| serde_json::json!({ "addr": p.addr().to_string(), "bits": p.bits() }))
                .collect()
        };
        serde_json::json!({
            "name": self.name,
            "addresses": prefixes(&self.addresses),
            "routes": prefixes(&self.routes),
            "dns": self.dns.iter().map(|d| d.to_string()).collect::<Vec<_>>(),
            "mtu": self.mtu,
            "server": self.server.ip().to_string(),
            "excluded_apps": self.excluded_apps,
        })
        .to_string()
    }
}

/// What only the platform's VPN service can do.
pub trait Platform: Send + Sync + 'static {
    /// Configure the tunnel interface and hand back its device. Called
    /// again, with the previous device still open, when a reconnect changes
    /// the configuration (a new address from the server).
    fn establish(&self, iface: &Interface) -> Result<Arc<dyn TunDevice>, String>;

    /// Keep `socket` out of the tunnel's routes (`VpnService.protect`). A
    /// no-op where the service's own sockets bypass the tunnel anyway.
    fn protect(&self, socket: &UdpSocket) -> io::Result<()>;

    /// The status changed.
    fn status(&self, status: &VpnStatus);
}

/// The waits, shortened by tests.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How long a new tunnel to one of our servers may take to complete its
    /// first handshake before another server is tried.
    pub first_handshake: Duration,
    /// The wait before the second attempt; doubled for each one after.
    pub retry_first: Duration,
    pub retry_max: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            first_handshake: Duration::from_secs(15),
            retry_first: Duration::from_secs(1),
            retry_max: Duration::from_secs(60),
        }
    }
}

enum Cmd {
    Stop,
    Network {
        online: bool,
    },
    /// From the tunnel of that generation.
    Tunnel(u64, TunnelEvent),
}

struct Shared {
    status: Mutex<VpnStatus>,
    tunnel: Mutex<Option<Tunnel>>,
}

/// A running session. Dropping it stops it.
pub struct Session {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(store: Store, api: Api, platform: Arc<dyn Platform>) -> io::Result<Self> {
        Self::start_with(store, api, platform, Timing::default(), &connect::tcp_probe)
    }

    pub fn start_with(
        store: Store,
        api: Api,
        platform: Arc<dyn Platform>,
        timing: Timing,
        probe: &'static (dyn Fn(&kynvpn_core::Server) -> Option<Duration> + Sync),
    ) -> io::Result<Self> {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            status: Mutex::new(VpnStatus {
                state: VpnState::Connecting,
                ..VpnStatus::default()
            }),
            tunnel: Mutex::new(None),
        });
        let sup = Supervisor {
            store,
            api,
            platform,
            timing,
            probe,
            rx,
            tx: tx.clone(),
            shared: shared.clone(),
            generation: 0,
            online: true,
            connected_once: false,
        };
        let thread = std::thread::Builder::new()
            .name("kyn-session".into())
            .spawn(move || sup.run())?;
        Ok(Self {
            tx,
            shared,
            thread: Some(thread),
        })
    }

    /// The default network changed, or went away, or came back.
    pub fn network_changed(&self, online: bool) {
        let _ = self.tx.send(Cmd::Network { online });
    }

    /// The status, with the counters as they are now.
    pub fn status(&self) -> VpnStatus {
        self.shared.current()
    }

    /// Take the tunnel down and wait until it is.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Shared {
    fn current(&self) -> VpnStatus {
        let mut s = self.status.lock().expect("status lock").clone();
        if let Some(t) = self.tunnel.lock().expect("tunnel lock").as_ref() {
            let stats = t.stats();
            s.rx_bytes = stats.rx_bytes;
            s.tx_bytes = stats.tx_bytes;
        }
        s
    }
}

/// How a wait or a phase ended.
enum Next {
    /// Go (back) to connecting.
    Reconnect,
    /// The session is over.
    Stop,
}

struct Supervisor {
    store: Store,
    api: Api,
    platform: Arc<dyn Platform>,
    timing: Timing,
    probe: &'static (dyn Fn(&kynvpn_core::Server) -> Option<Duration> + Sync),
    rx: Receiver<Cmd>,
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    /// Counts tunnels, to tell a stopped one's late events apart.
    generation: u64,
    online: bool,
    connected_once: bool,
}

impl Supervisor {
    fn run(mut self) {
        let mut retry = self.timing.retry_first;
        loop {
            match self.connect() {
                // Up and handshaken at least once: start over on the delays.
                Ok(true) => retry = self.timing.retry_first,
                Ok(false) => {}
                Err(Next::Stop) => break,
                Err(Next::Reconnect) => {}
            }
            // Came back from a tunnel that was working: once more at once.
            // Anything else waits, longer each time.
            let wait = if retry == self.timing.retry_first && self.connected_once {
                Duration::ZERO
            } else {
                retry
            };
            retry = (retry * 2).min(self.timing.retry_max);
            if let Next::Stop = self.wait(wait) {
                break;
            }
        }
        // Stopped, or failed for good: take the tunnel down.
        if let Some(t) = self.shared.tunnel.lock().expect("tunnel lock").take() {
            t.stop();
        }
        // A failure stays as the last word on why; otherwise it is over.
        let ended = {
            let mut s = self.shared.status.lock().expect("status lock");
            (s.state != VpnState::Failed).then(|| {
                *s = VpnStatus::disconnected();
                s.clone()
            })
        };
        if let Some(ended) = ended {
            self.platform.status(&ended);
        }
    }

    /// One attempt: prepare, bring up, and run until it is lost.
    /// `Ok(true)` if the tunnel had connected before it was lost.
    fn connect(&mut self) -> Result<bool, Next> {
        let state = if self.connected_once {
            VpnState::Reconnecting
        } else {
            VpnState::Connecting
        };
        self.set(|s| s.state = state);

        let prepared = match connect::prepare(&self.store, &self.api, self.probe) {
            Ok(p) => p,
            Err(e) => return self.attempt_failed(e),
        };
        let endpoint = match prepared.endpoint {
            Some(e) => e,
            None => match resolve_endpoint(&prepared.config.peer.endpoint) {
                Ok(e) => e,
                Err(e) => return self.attempt_failed(VpnError::Network(e.to_string())),
            },
        };
        let socket = match self.socket(&endpoint) {
            Ok(s) => s,
            Err(e) => return self.attempt_failed(VpnError::Network(e.to_string())),
        };
        let tun = match self
            .platform
            .establish(&self.interface(&prepared, endpoint))
        {
            Ok(t) => t,
            Err(e) => return self.attempt_failed(VpnError::Interface(e)),
        };

        self.generation += 1;
        let generation = self.generation;
        let events = Mutex::new(self.tx.clone());
        // The new interface is in place: the old tunnel can go.
        let old = self.shared.tunnel.lock().expect("tunnel lock").take();
        drop(old);
        let tunnel = match Tunnel::start(&prepared.config, endpoint, tun, socket, move |e| {
            let _ = events
                .lock()
                .expect("events lock")
                .send(Cmd::Tunnel(generation, e));
        }) {
            Ok(t) => t,
            Err(e) => return self.attempt_failed(VpnError::Network(e.to_string())),
        };
        *self.shared.tunnel.lock().expect("tunnel lock") = Some(tunnel);
        self.set(|s| {
            s.location = Some(prepared.location.clone());
            s.country = prepared.country.clone();
        });

        self.run_tunnel(&prepared, generation)
    }

    /// A failed attempt: fatal errors end the session, the rest are retried.
    fn attempt_failed(&mut self, e: VpnError) -> Result<bool, Next> {
        if matches!(e, VpnError::Network(_)) {
            self.set(|s| s.error = Some(e));
            Ok(false)
        } else {
            self.set(|s| {
                s.state = VpnState::Failed;
                s.error = Some(e);
            });
            Err(Next::Stop)
        }
    }

    fn run_tunnel(&mut self, prepared: &Prepared, generation: u64) -> Result<bool, Next> {
        let ours = self.store.settings().mode == Mode::Account;
        let started = Instant::now();
        let mut connected = false;
        loop {
            // One of our servers that doesn't answer a first handshake soon
            // is given up on for another; an imported tunnel has only the
            // one, and WireGuard's own timers.
            let cmd = if ours && !connected {
                let left = self
                    .timing
                    .first_handshake
                    .saturating_sub(started.elapsed());
                match self.rx.recv_timeout(left) {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => {
                        self.set(|s| s.error = Some(VpnError::Network("no handshake".into())));
                        return Ok(false);
                    }
                    Err(RecvTimeoutError::Disconnected) => return Err(Next::Stop),
                }
            } else {
                self.rx.recv().map_err(|_| Next::Stop)?
            };
            match cmd {
                Cmd::Stop => return Err(Next::Stop),
                Cmd::Tunnel(g, _) if g != generation => {}
                Cmd::Tunnel(_, TunnelEvent::HandshakeComplete) => {
                    if !connected || self.state() != VpnState::Connected {
                        connected = true;
                        self.connected_once = true;
                        self.set(|s| {
                            s.state = VpnState::Connected;
                            s.error = None;
                            s.since = Some(now());
                        });
                    }
                }
                Cmd::Tunnel(_, TunnelEvent::HandshakeFailed) => {
                    self.set(|s| {
                        if s.state == VpnState::Connected {
                            s.state = VpnState::Reconnecting;
                        }
                        s.error = Some(VpnError::Network("the server stopped answering".into()));
                    });
                    if ours {
                        // Our key may no longer be known there: register again.
                        return Ok(connected);
                    }
                    self.refresh_endpoint(prepared);
                }
                Cmd::Tunnel(_, TunnelEvent::Error(e)) => {
                    // The device is gone: Android revoked the VPN (another
                    // one took over), or the OS closed it.
                    self.set(|s| {
                        s.state = VpnState::Failed;
                        s.error = Some(VpnError::Interface(e));
                    });
                    return Err(Next::Stop);
                }
                Cmd::Network { online } => {
                    self.online = online;
                    if online {
                        self.network_changed(prepared);
                    }
                }
            }
        }
    }

    /// A new default network: a new socket on it, and a packet to tell the
    /// server where we are now.
    fn network_changed(&mut self, prepared: &Prepared) {
        let guard = self.shared.tunnel.lock().expect("tunnel lock");
        let Some(tunnel) = guard.as_ref() else {
            return;
        };
        let mut endpoint = tunnel.endpoint();
        if prepared.endpoint.is_none()
            && let Ok(e) = resolve_endpoint(&prepared.config.peer.endpoint)
        {
            // The name may resolve differently here (IPv6 only, say).
            endpoint = e;
        }
        if let Ok(socket) = self.socket(&endpoint) {
            tunnel.set_endpoint(endpoint);
            let _ = tunnel.rebind(socket);
        }
        tunnel.handshake();
    }

    /// An imported tunnel's server stopped answering: its name may point
    /// somewhere else by now.
    fn refresh_endpoint(&mut self, prepared: &Prepared) {
        let Ok(endpoint) = resolve_endpoint(&prepared.config.peer.endpoint) else {
            return;
        };
        let guard = self.shared.tunnel.lock().expect("tunnel lock");
        let Some(tunnel) = guard.as_ref() else {
            return;
        };
        if endpoint != tunnel.endpoint()
            && let Ok(socket) = self.socket(&endpoint)
        {
            tunnel.set_endpoint(endpoint);
            let _ = tunnel.rebind(socket);
        }
    }

    fn socket(&self, endpoint: &SocketAddr) -> io::Result<UdpSocket> {
        let socket = bind_socket_for(endpoint)?;
        self.platform.protect(&socket)?;
        Ok(socket)
    }

    fn interface(&self, p: &Prepared, endpoint: SocketAddr) -> Interface {
        Interface {
            name: p.location.clone(),
            addresses: p.config.addresses.clone(),
            routes: p.config.peer.allowed_ips.clone(),
            dns: p.config.dns.clone(),
            mtu: p.config.mtu,
            server: endpoint,
            excluded_apps: self.store.settings().excluded_apps,
        }
    }

    /// Wait before the next attempt: `delay`, or for as long as there is no
    /// network. A network that changes ends the wait early.
    fn wait(&mut self, delay: Duration) -> Next {
        let until = Instant::now() + delay;
        loop {
            let cmd = if self.online {
                match self
                    .rx
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => return Next::Reconnect,
                    Err(RecvTimeoutError::Disconnected) => return Next::Stop,
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => c,
                    Err(_) => return Next::Stop,
                }
            };
            match cmd {
                Cmd::Stop => return Next::Stop,
                Cmd::Network { online } => {
                    self.online = online;
                    if online {
                        return Next::Reconnect;
                    }
                }
                // The tunnel being replaced: whatever it says, we are
                // already reconnecting.
                Cmd::Tunnel(..) => {}
            }
        }
    }

    fn state(&self) -> VpnState {
        self.shared.status.lock().expect("status lock").state
    }

    /// Change the status and tell the platform, if it did change.
    fn set(&self, f: impl FnOnce(&mut VpnStatus)) {
        let changed = {
            let mut s = self.shared.status.lock().expect("status lock");
            let before = s.clone();
            f(&mut s);
            (*s != before).then(|| s.clone())
        };
        if changed.is_some() {
            self.platform.status(&self.shared.current());
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
