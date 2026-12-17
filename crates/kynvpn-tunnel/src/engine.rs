//! The engine: three threads around one `wg::Handler`.
//!
//! - **outbound** reads the TUN device, encrypts, sends to the server;
//! - **inbound** receives from the server, decrypts, writes to the TUN device
//!   (and answers handshake responses and cookies);
//! - **timers** runs the WireGuard timers (handshake retries, rekeys,
//!   keepalives).
//!
//! None of them polls. The I/O threads block until there is a packet (or a
//! [`Waker`] says to stop or to pick up a new socket), and the timer thread
//! sleeps until the handler's next deadline, which is `None` for an idle
//! tunnel with no persistent keepalive: such a tunnel doesn't wake the CPU.
//!
//! The socket sits behind a lock so [`Tunnel::rebind`] can swap it when the
//! phone changes networks.

use crate::TunDevice;
use crate::log::log;
use crate::wake::{Ready, Waker};
use kynvpn_core::TunnelConfig;
use pktkit::wg::{self, Handler, NoisePublicKey, PacketType, TimerAction};
use std::collections::VecDeque;
use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

/// Packets held while a handshake completes.
const PENDING_MAX: usize = 64;
/// Largest datagram: an encrypted packet at any MTU we'd configure.
const BUF: usize = 65535;
/// The shortest the timer thread sleeps. The handler's deadline is "never
/// later than the timer it stands for" and may be earlier, so a deadline
/// that a poll doesn't clear must not become a busy loop.
const MIN_SLEEP: Duration = Duration::from_millis(10);

/// The least time between two handshakes started by [`Tunnel::rebind`] and
/// its like, outside the timers' own pace.
const NUDGE_APART: Duration = Duration::from_millis(250);

/// Something the UI should hear about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TunnelEvent {
    /// A handshake with the server completed (first connect, or a rekey).
    HandshakeComplete,
    /// The server didn't answer handshakes for about 90 s. The engine tries
    /// again when there is traffic to send, or on [`Tunnel::handshake`].
    HandshakeFailed,
    /// An I/O thread hit an error it couldn't get past and stopped.
    Error(String),
}

/// Traffic counters, for the connection screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes received from the server, as WireGuard messages (what `wg show`
    /// calls "transfer").
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    /// Wall-clock time of the last completed handshake.
    pub last_handshake: Option<SystemTime>,
}

#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    #[error("could not resolve endpoint {0}")]
    Resolve(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Resolve a `host:port` endpoint (also `[v6]:port`) to an address, IPv4
/// first: a phone's IPv4 is the path more likely to pass UDP.
///
/// This is a blocking DNS lookup. The platform layer calls it where the
/// lookup can't go into the tunnel being set up.
pub fn resolve_endpoint(endpoint: &str) -> Result<SocketAddr, TunnelError> {
    let err = || TunnelError::Resolve(endpoint.to_string());
    let addrs: Vec<SocketAddr> = endpoint.to_socket_addrs().map_err(|_| err())?.collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
        .ok_or_else(err)
}

/// An unconnected UDP socket of `endpoint`'s family, on any port.
pub fn bind_socket_for(endpoint: &SocketAddr) -> io::Result<UdpSocket> {
    match endpoint {
        SocketAddr::V4(_) => UdpSocket::bind("0.0.0.0:0"),
        SocketAddr::V6(_) => UdpSocket::bind("[::]:0"),
    }
}

/// What the timer thread is doing, for the threads that arm timers.
enum TimerState {
    /// Running the timers; it reads the deadline again if `rung`.
    Working,
    /// Asleep until then (`None`: until rung).
    Sleeping(Option<Instant>),
}

struct TimerSleep {
    state: TimerState,
    rung: bool,
}

struct Inner {
    handler: Arc<Handler>,
    peer: NoisePublicKey,
    endpoint: RwLock<SocketAddr>,
    socket: RwLock<Arc<UdpSocket>>,
    /// Interrupts the inbound thread's wait on the socket.
    socket_waker: Waker,
    tun: Arc<dyn TunDevice>,
    stop: AtomicBool,
    failed: AtomicBool,
    /// The tunnel has no IPv6 address: IPv6 packets routed into it are
    /// answered "no route" rather than sent to a server that drops them.
    reject_v6: bool,
    /// Datagrams the handler refused, for the log.
    rejected: AtomicU64,
    /// When a handshake was last started outside the timers.
    nudged: Mutex<Option<Instant>>,
    pending: Mutex<VecDeque<Vec<u8>>>,
    timer: Mutex<TimerSleep>,
    timer_cv: Condvar,
    on_event: Box<dyn Fn(TunnelEvent) + Send + Sync>,
}

/// A running tunnel. Dropping it stops it.
pub struct Tunnel {
    inner: Arc<Inner>,
    threads: Vec<JoinHandle<()>>,
}

impl Tunnel {
    /// Bring the tunnel up and send the first handshake.
    ///
    /// `endpoint` is the server's address, resolved by the caller (outside
    /// the tunnel, see [`resolve_endpoint`]). `socket` must be of the
    /// endpoint's family ([`bind_socket_for`]) and, on Android, already
    /// protected from the tunnel's routes.
    pub fn start(
        cfg: &TunnelConfig,
        endpoint: SocketAddr,
        tun: Arc<dyn TunDevice>,
        socket: UdpSocket,
        on_event: impl Fn(TunnelEvent) + Send + Sync + 'static,
    ) -> Result<Self, TunnelError> {
        let handler =
            Handler::new(wg::Config::default().private_key(cfg.private_key.to_private()))?;
        let peer = cfg.peer.public_key.to_public();
        match &cfg.peer.preshared_key {
            Some(psk) => handler.add_peer_with_psk(peer, psk.to_preshared()),
            None => handler.add_peer(peer),
        }
        handler.set_persistent_keepalive(&peer, cfg.peer.persistent_keepalive);
        socket.set_nonblocking(true)?;

        let inner = Arc::new(Inner {
            handler,
            peer,
            endpoint: RwLock::new(endpoint),
            socket: RwLock::new(Arc::new(socket)),
            socket_waker: Waker::new()?,
            tun,
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            reject_v6: !cfg.addresses.iter().any(|a| a.is_v6()),
            rejected: AtomicU64::new(0),
            nudged: Mutex::new(None),
            pending: Mutex::new(VecDeque::new()),
            timer: Mutex::new(TimerSleep {
                state: TimerState::Working,
                rung: false,
            }),
            timer_cv: Condvar::new(),
            on_event: Box::new(on_event),
        });

        log!("tunnel: starting, server {endpoint}");
        let init = inner.handler.initiate_handshake(&peer)?;
        inner.send(&init);

        let mut tunnel = Self {
            inner,
            threads: Vec::new(),
        };
        for (name, f) in [
            ("kyn-out", Inner::outbound as fn(&Inner)),
            ("kyn-in", Inner::inbound),
            ("kyn-timers", Inner::timers),
        ] {
            let i = tunnel.inner.clone();
            // If a later spawn fails, dropping `tunnel` stops the earlier ones.
            let t = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || f(&i))?;
            tunnel.threads.push(t);
        }
        Ok(tunnel)
    }

    /// Switch to a new UDP socket after a network change. The session
    /// carries on; a keepalive goes out at once so the server learns our new
    /// address without waiting for traffic (or, with no session, a
    /// handshake is started).
    pub fn rebind(&self, socket: UdpSocket) -> io::Result<()> {
        socket.set_nonblocking(true)?;
        log!("tunnel: new socket {:?}", socket.local_addr().ok());
        *self.inner.socket.write().expect("socket lock") = Arc::new(socket);
        self.inner.socket_waker.wake();
        self.nudge();
        Ok(())
    }

    /// Change the server's address (the endpoint's name resolved again).
    /// The socket must be of the same family; use [`rebind`](Self::rebind)
    /// first when it isn't.
    pub fn set_endpoint(&self, endpoint: SocketAddr) {
        let changed = {
            let mut current = self.inner.endpoint.write().expect("endpoint lock");
            let changed = *current != endpoint;
            *current = endpoint;
            changed
        };
        if changed {
            log!("tunnel: server is now {endpoint}");
            self.nudge();
        }
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.inner.endpoint()
    }

    /// Start a handshake now, if there is no session: after
    /// [`TunnelEvent::HandshakeFailed`], when the network is back.
    pub fn handshake(&self) {
        if !self.is_connected() {
            self.nudge();
        }
    }

    /// Tell the server where we are, now: a keepalive on a live session,
    /// else a new handshake. Not left to the timers, which would wait out
    /// the five seconds since the last attempt, whose answer went to the
    /// address or the socket we no longer have.
    fn nudge(&self) {
        let i = &self.inner;
        let packet = i.handler.generate_keepalive(&i.peer).or_else(|e| {
            // A new initiation makes the one before it worthless, and a
            // server refuses two within a few milliseconds: two nudges in a
            // row (a new address, then a new socket) must send only one.
            let mut last = i.nudged.lock().expect("nudge lock");
            if last.is_some_and(|t| t.elapsed() < NUDGE_APART) {
                return Err(e);
            }
            *last = Some(Instant::now());
            i.handler.initiate_handshake(&i.peer)
        });
        if let Ok(packet) = packet {
            i.send(&packet);
        }
        i.timer_armed();
    }

    pub fn stats(&self) -> Stats {
        let info = self.inner.handler.get_peer_info(&self.inner.peer);
        info.map_or_else(Stats::default, |p| Stats {
            rx_bytes: p.rx_bytes,
            tx_bytes: p.tx_bytes,
            last_handshake: p.last_handshake_time,
        })
    }

    /// Whether there is a session to send on right now.
    pub fn is_connected(&self) -> bool {
        self.inner.handler.has_session(&self.inner.peer)
    }

    /// Stop the threads and wait for them.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let i = &self.inner;
        i.stop.store(true, Ordering::SeqCst);
        i.tun.wake();
        i.socket_waker.wake();
        {
            let mut st = i.timer.lock().expect("timer lock");
            st.rung = true;
            i.timer_cv.notify_all();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let _ = i.handler.close();
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Inner {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    fn socket(&self) -> Arc<UdpSocket> {
        self.socket.read().expect("socket lock").clone()
    }

    fn endpoint(&self) -> SocketAddr {
        *self.endpoint.read().expect("endpoint lock")
    }

    fn send(&self, datagram: &[u8]) {
        // Losing a datagram is normal on a phone (no route for a moment
        // during a network change); WireGuard's timers recover.
        let _ = self.socket().send_to(datagram, self.endpoint());
    }

    /// Report an error the tunnel can't get past, once.
    fn fail(&self, what: &str, e: io::Error) {
        if !self.stopped() && !self.failed.swap(true, Ordering::SeqCst) {
            log!("tunnel: {what}: {e}");
            (self.on_event)(TunnelEvent::Error(format!("{what}: {e}")));
        }
    }

    /// Called after anything that may have moved the handler's next deadline
    /// earlier (see `Handler::next_timer_deadline`): wake the timer thread
    /// if it would otherwise sleep past it.
    fn timer_armed(&self) {
        let deadline = self.handler.next_timer_deadline();
        let mut st = self.timer.lock().expect("timer lock");
        let ring = match (&st.state, deadline) {
            (TimerState::Working, _) => true,
            (TimerState::Sleeping(_), None) => false,
            (TimerState::Sleeping(None), Some(_)) => true,
            (TimerState::Sleeping(Some(until)), Some(d)) => d < *until,
        };
        if ring && !st.rung {
            st.rung = true;
            self.timer_cv.notify_one();
        }
    }

    fn outbound(&self) {
        let mut buf = vec![0u8; BUF];
        while !self.stopped() {
            let n = match self.tun.read(&mut buf) {
                Ok(Some(n)) if n > 0 => n,
                Ok(_) => continue,
                Err(e) => return self.fail("tun read", e),
            };
            let packet = &buf[..n];
            if self.reject_v6 && packet[0] >> 4 == 6 {
                if let Some(reply) = crate::reject::icmpv6_no_route(packet)
                    && let Err(e) = self.tun.write(&reply)
                {
                    return self.fail("tun write", e);
                }
                continue;
            }
            match self.handler.encrypt(packet, &self.peer) {
                Ok(ct) => self.send(&ct),
                Err(_) => {
                    // No session (yet, or any more): encrypt() asked the
                    // timers for a handshake. Hold the packet for it.
                    let mut q = self.pending.lock().expect("pending lock");
                    if q.len() == PENDING_MAX {
                        q.pop_front();
                    }
                    q.push_back(packet.to_vec());
                }
            }
            self.timer_armed();
        }
    }

    fn inbound(&self) {
        let mut buf = vec![0u8; BUF];
        while !self.stopped() {
            let socket = self.socket();
            match self.socket_waker.wait(socket.as_raw_fd()) {
                // Stopping, or a new socket: look again.
                Ok(Ready::Woken) => continue,
                Ok(Ready::Fd) => {}
                Err(e) => return self.fail("udp wait", e),
            }
            // Take everything that's there before waiting again.
            loop {
                let (n, from) = match socket.recv_from(&mut buf) {
                    Ok(v) => v,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // ICMP errors (port unreachable, no route) surface here
                    // on some systems; they aren't the socket failing.
                    Err(_) => break,
                };
                if from != self.endpoint() {
                    continue;
                }
                self.received(&buf[..n], &from);
                if self.stopped() {
                    return;
                }
            }
        }
    }

    fn received(&self, datagram: &[u8], from: &SocketAddr) {
        let r = match self.handler.process_packet(datagram, from) {
            Ok(r) => r,
            Err(e) => {
                // Stray or replayed datagrams are normal; a stream of them
                // is not, and says what is wrong.
                let n = self.rejected.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 5 || n.is_multiple_of(500) {
                    log!(
                        "tunnel: datagram of {} bytes refused ({n}): {e}",
                        datagram.len()
                    );
                }
                return;
            }
        };
        match r.ty {
            PacketType::TransportData => {
                if let Err(e) = self.tun.write(&r.data) {
                    self.fail("tun write", e);
                }
            }
            PacketType::HandshakeResponse => {
                if !r.response.is_empty() {
                    self.send(&r.response);
                }
                self.flush_pending();
                log!("tunnel: handshake complete");
                (self.on_event)(TunnelEvent::HandshakeComplete);
            }
            PacketType::CookieReply => self.send(&r.response),
            // The timers retry the handshake, now with the cookie.
            PacketType::CookieReceived | PacketType::Keepalive => {}
        }
        self.timer_armed();
    }

    fn flush_pending(&self) {
        let queued: Vec<_> = self
            .pending
            .lock()
            .expect("pending lock")
            .drain(..)
            .collect();
        for p in queued {
            if let Ok(ct) = self.handler.encrypt(&p, &self.peer) {
                self.send(&ct);
            }
        }
    }

    fn timers(&self) {
        loop {
            if self.stopped() {
                return;
            }
            for action in self.handler.poll_timers() {
                match action {
                    TimerAction::SendHandshake { packet, .. }
                    | TimerAction::SendKeepalive { packet, .. } => self.send(&packet),
                    TimerAction::HandshakeFailed { .. } => {
                        log!("tunnel: no answer to handshakes");
                        self.pending.lock().expect("pending lock").clear();
                        (self.on_event)(TunnelEvent::HandshakeFailed);
                    }
                    // Non-exhaustive: an action added later has nothing we
                    // know to send.
                    _ => {}
                }
            }
            self.handler.maintenance();

            let mut st = self.timer.lock().expect("timer lock");
            if st.rung {
                // Armed while we were working: the deadline may be due.
                st.rung = false;
                continue;
            }
            // Read under the lock: a timer armed from here on finds us
            // Sleeping and compares with this deadline.
            let deadline = self
                .handler
                .next_timer_deadline()
                .map(|d| d.max(Instant::now() + MIN_SLEEP));
            st.state = TimerState::Sleeping(deadline);
            while !st.rung && !self.stopped() {
                match deadline {
                    None => st = self.timer_cv.wait(st).expect("timer lock"),
                    Some(d) => {
                        let now = Instant::now();
                        if now >= d {
                            break;
                        }
                        st = self
                            .timer_cv
                            .wait_timeout(st, d - now)
                            .expect("timer lock")
                            .0;
                    }
                }
            }
            st.rung = false;
            st.state = TimerState::Working;
        }
    }
}
