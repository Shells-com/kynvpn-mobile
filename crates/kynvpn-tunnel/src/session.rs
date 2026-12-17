//! The VPN service's brain, the same on Android and iOS: bring the tunnel
//! up from the stored settings, keep it up, and say what state it is in.
//!
//! The platform's service (Android's `VpnService`, iOS's Packet Tunnel
//! provider) keeps one [`Session`] for the life of its process and
//! implements [`Platform`] for the three things only it can do: configure
//! the OS's tunnel interface, keep our UDP socket out of the tunnel, and
//! show the status. [`Session::connect`] and [`Session::disconnect`] return
//! at once, from any thread (Android calls its service on the main thread);
//! one thread does the work, so nothing it does can overlap.
//!
//! A session never gives up on a network problem; it waits (for the network
//! to come back, when there is none) and tries again. It stops on what only
//! the user can fix: signed out, nothing to connect with, the OS refusing
//! the interface. While it reconnects, the old tunnel stays in place with
//! nothing going through it, so traffic waits rather than leaving outside
//! the VPN.

use crate::log::log;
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
    /// What is wanted changed (connect, disconnect), or the session ends.
    Changed,
    /// The network changed, at that moment.
    Network { online: bool, at: Instant },
    /// From the tunnel of that generation.
    Tunnel(u64, TunnelEvent),
}

/// What is wanted, and what is.
struct State {
    /// The tunnel should be up.
    on: bool,
    /// Counts the calls to connect and disconnect: work begun under an
    /// older number is abandoned, and may not touch the status.
    epoch: u64,
    quit: bool,
    status: VpnStatus,
}

struct Shared {
    state: Mutex<State>,
    /// The running tunnel. Held while a new one is put in place, so a
    /// disconnect can't slip in between and leave it up.
    tunnel: Mutex<Option<Tunnel>>,
    /// Serializes status notifications, each sending the status as it is
    /// when it goes out: the last one heard is always the latest.
    publishing: Mutex<()>,
    platform: Arc<dyn Platform>,
}

/// The session: one per process, idle until [`connect`](Self::connect).
pub struct Session {
    tx: Mutex<Sender<Cmd>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    pub fn new(store: Store, api: Api, platform: Arc<dyn Platform>) -> io::Result<Self> {
        Self::with(store, api, platform, Timing::default(), &connect::tcp_probe)
    }

    pub fn with(
        store: Store,
        api: Api,
        platform: Arc<dyn Platform>,
        timing: Timing,
        probe: &'static (dyn Fn(&kynvpn_core::Server) -> Option<Duration> + Sync),
    ) -> io::Result<Self> {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                on: false,
                epoch: 0,
                quit: false,
                status: VpnStatus::disconnected(),
            }),
            tunnel: Mutex::new(None),
            publishing: Mutex::new(()),
            platform,
        });
        let sup = Supervisor {
            store,
            api,
            timing,
            probe,
            rx,
            tx: tx.clone(),
            shared: shared.clone(),
            epoch: 0,
            generation: 0,
            online: true,
            connected_once: false,
        };
        let thread = std::thread::Builder::new()
            .name("kyn-session".into())
            .spawn(move || sup.run())?;
        Ok(Self {
            tx: Mutex::new(tx),
            shared,
            thread: Some(thread),
        })
    }

    fn send(&self, cmd: Cmd) {
        let _ = self.tx.lock().expect("session sender").send(cmd);
    }

    /// Bring the tunnel up from the stored settings. While it is up (or
    /// coming up), start over with the settings as they are now.
    pub fn connect(&self) {
        {
            let mut st = self.shared.state.lock().expect("state lock");
            st.on = true;
            st.epoch += 1;
            // What is up stays up, and says so, until its replacement is.
            let reconnecting = st.status.is_active() && st.status.since.is_some();
            st.status = VpnStatus {
                state: if reconnecting {
                    VpnState::Reconnecting
                } else {
                    VpnState::Connecting
                },
                error: None,
                ..if reconnecting {
                    st.status.clone()
                } else {
                    VpnStatus::default()
                }
            };
        }
        self.shared.publish();
        self.send(Cmd::Changed);
    }

    /// Take the tunnel down. It is down when this returns.
    pub fn disconnect(&self) {
        self.shared.take_down(false);
        self.send(Cmd::Changed);
    }

    /// The default network changed, or went away, or came back.
    pub fn network_changed(&self, online: bool) {
        self.send(Cmd::Network {
            online,
            at: Instant::now(),
        });
    }

    /// The status, with the counters as they are now.
    pub fn status(&self) -> VpnStatus {
        self.shared.current()
    }

    /// Take the tunnel down and end the session's thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.take_down(true);
        self.send(Cmd::Changed);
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
        let mut s = self.state.lock().expect("state lock").status.clone();
        // Not while a new tunnel is being put in place: the counters can
        // wait, the caller (a UI's tick) can't.
        if let Ok(guard) = self.tunnel.try_lock()
            && let Some(t) = guard.as_ref()
        {
            let stats = t.stats();
            s.rx_bytes = stats.rx_bytes;
            s.tx_bytes = stats.tx_bytes;
        }
        s
    }

    /// Tell the platform the status as it is now.
    fn publish(&self) {
        let _one_at_a_time = self.publishing.lock().expect("publish lock");
        let status = self.current();
        log!(
            "session: {:?}{}",
            status.state,
            status
                .error
                .as_ref()
                .map(|e| format!(" ({e:?})"))
                .unwrap_or_default()
        );
        self.platform.status(&status);
    }

    /// The user's disconnect (or the end of the session): no longer wanted,
    /// and down before this returns.
    fn take_down(&self, quit: bool) {
        let changed = {
            let mut st = self.state.lock().expect("state lock");
            st.on = false;
            st.quit |= quit;
            st.epoch += 1;
            let changed = st.status != VpnStatus::disconnected();
            st.status = VpnStatus::disconnected();
            changed
        };
        let old = self.tunnel.lock().expect("tunnel lock").take();
        drop(old);
        if changed {
            self.publish();
        }
    }
}

/// Why an attempt, a tunnel or a wait ended.
enum Next {
    /// Try (again), after a wait.
    Retry,
    /// What is wanted changed: look at it again, at once.
    Changed,
}

struct Supervisor {
    store: Store,
    api: Api,
    timing: Timing,
    probe: &'static (dyn Fn(&kynvpn_core::Server) -> Option<Duration> + Sync),
    rx: Receiver<Cmd>,
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    /// The epoch the work in hand was begun under.
    epoch: u64,
    /// Counts tunnels, to tell a stopped one's late events apart.
    generation: u64,
    online: bool,
    /// Under this epoch.
    connected_once: bool,
}

impl Supervisor {
    fn run(mut self) {
        loop {
            // Idle until a tunnel is wanted.
            let (on, epoch, quit) = {
                let st = self.shared.state.lock().expect("state lock");
                (st.on, st.epoch, st.quit)
            };
            if quit {
                return;
            }
            if !on {
                match self.rx.recv() {
                    Ok(Cmd::Network { online, .. }) => self.online = online,
                    Ok(_) => {}
                    Err(_) => return,
                }
                continue;
            }
            self.epoch = epoch;
            self.connected_once = false;
            self.keep_up();
        }
    }

    /// Whether what is wanted is still what this work was begun for.
    fn current(&self) -> bool {
        self.shared.state.lock().expect("state lock").epoch == self.epoch
    }

    /// Connect, and again whenever the tunnel is lost, until what is wanted
    /// changes or only the user can help.
    fn keep_up(&mut self) {
        let mut retry = self.timing.retry_first;
        loop {
            let was_connected = match self.connect() {
                Ok(c) => c,
                Err(Next::Changed) => return,
                Err(Next::Retry) => false,
            };
            // Lost a tunnel that was working: once more at once. Anything
            // else waits, longer each time.
            let wait = if was_connected {
                retry = self.timing.retry_first;
                Duration::ZERO
            } else {
                let w = retry;
                retry = (retry * 2).min(self.timing.retry_max);
                w
            };
            if let Next::Changed = self.wait(wait) {
                return;
            }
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
        self.set(|s| {
            if s.since.is_none() || state == VpnState::Reconnecting {
                s.state = state;
            }
        });

        // The slow part: the API, a DNS lookup. What is wanted may change
        // meanwhile; it is looked at again before anything is touched.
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
        // A network change heard before this is one the socket was made
        // after: it is already on that network.
        let socket_made = Instant::now();
        let socket = match self.socket(&endpoint) {
            Ok(s) => s,
            Err(e) => return self.attempt_failed(VpnError::Network(e.to_string())),
        };
        let iface = self.interface(&prepared, endpoint);

        self.generation += 1;
        let generation = self.generation;
        let events = Mutex::new(self.tx.clone());
        let started = {
            // Held from the check to the new tunnel being in place: a
            // disconnect either came before (and nothing is brought up) or
            // comes after (and takes this tunnel down).
            let mut slot = self.shared.tunnel.lock().expect("tunnel lock");
            if !self.current() {
                return Err(Next::Changed);
            }
            match self.shared.platform.establish(&iface) {
                Err(e) => Err(VpnError::Interface(e)),
                Ok(tun) => {
                    // The new interface is in place: the old tunnel can go.
                    drop(slot.take());
                    Tunnel::start(&prepared.config, endpoint, tun, socket, move |e| {
                        let _ = events
                            .lock()
                            .expect("events lock")
                            .send(Cmd::Tunnel(generation, e));
                    })
                    .map(|t| *slot = Some(t))
                    .map_err(|e| VpnError::Network(e.to_string()))
                }
            }
        };
        if let Err(e) = started {
            return self.attempt_failed(e);
        }
        self.set(|s| {
            s.location = Some(prepared.location.clone());
            s.country = prepared.country.clone();
        });

        self.run_tunnel(&prepared, generation, socket_made)
    }

    /// A failed attempt: what only the user can fix ends it, the rest is
    /// tried again.
    fn attempt_failed(&mut self, e: VpnError) -> Result<bool, Next> {
        if matches!(e, VpnError::Network(_)) {
            self.set(|s| s.error = Some(e));
            return Ok(false);
        }
        self.fail(e);
        Err(Next::Changed)
    }

    /// Give up: the tunnel comes down and nothing more is tried until the
    /// next connect.
    fn fail(&mut self, e: VpnError) {
        let failed = {
            let mut st = self.shared.state.lock().expect("state lock");
            let ours = st.epoch == self.epoch;
            if ours {
                st.on = false;
                st.status = VpnStatus::failed(e);
            }
            ours
        };
        if failed {
            drop(self.shared.tunnel.lock().expect("tunnel lock").take());
            self.shared.publish();
        }
    }

    fn run_tunnel(
        &mut self,
        prepared: &Prepared,
        generation: u64,
        socket_made: Instant,
    ) -> Result<bool, Next> {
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
                    Err(RecvTimeoutError::Disconnected) => return Err(Next::Changed),
                }
            } else {
                self.rx.recv().map_err(|_| Next::Changed)?
            };
            match cmd {
                Cmd::Changed => {
                    if !self.current() {
                        return Err(Next::Changed);
                    }
                }
                Cmd::Tunnel(g, _) if g != generation => {}
                Cmd::Tunnel(_, TunnelEvent::HandshakeComplete) => {
                    connected = true;
                    self.connected_once = true;
                    self.set(|s| {
                        if s.state != VpnState::Connected {
                            s.state = VpnState::Connected;
                            s.since = Some(now());
                        }
                        s.error = None;
                    });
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
                    // The device is gone: the OS took the VPN away (Android,
                    // when another VPN takes over), or closed it.
                    self.fail(VpnError::Interface(e));
                    return Err(Next::Changed);
                }
                Cmd::Network { online, at } => {
                    self.online = online;
                    // Queued while this tunnel was being prepared (Android
                    // reports every network when the watch begins): the
                    // socket is newer than the news.
                    if at < socket_made {
                        continue;
                    }
                    log!(
                        "session: network {}",
                        if online { "changed" } else { "lost" }
                    );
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
        tunnel.set_endpoint(endpoint);
        // The new socket tells the server where we are (or starts the
        // handshake over, if there is no session yet). Without one, the
        // old socket has to do.
        match self.socket(&endpoint) {
            Ok(socket) => {
                let _ = tunnel.rebind(socket);
            }
            Err(_) => tunnel.handshake(),
        }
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
        self.shared.platform.protect(&socket)?;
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
            if !self.current() {
                return Next::Changed;
            }
            let cmd = if self.online {
                match self
                    .rx
                    .recv_timeout(until.saturating_duration_since(Instant::now()))
                {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => return Next::Retry,
                    Err(RecvTimeoutError::Disconnected) => return Next::Changed,
                }
            } else {
                match self.rx.recv() {
                    Ok(c) => c,
                    Err(_) => return Next::Changed,
                }
            };
            match cmd {
                Cmd::Network { online, .. } => {
                    self.online = online;
                    // Back, or another network to try over.
                    if online {
                        return Next::Retry;
                    }
                }
                // Looked at on the way round; and the tunnel being replaced,
                // whatever it says, is already being replaced.
                Cmd::Changed | Cmd::Tunnel(..) => {}
            }
        }
    }

    /// Change the status and tell the platform, if it did change and this
    /// work is still what is wanted.
    fn set(&self, f: impl FnOnce(&mut VpnStatus)) {
        let changed = {
            let mut st = self.shared.state.lock().expect("state lock");
            if st.epoch != self.epoch {
                return;
            }
            let before = st.status.clone();
            f(&mut st.status);
            st.status != before
        };
        if changed {
            self.shared.publish();
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
