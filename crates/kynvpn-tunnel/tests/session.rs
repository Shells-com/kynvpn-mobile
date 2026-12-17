//! The session against a fake backend and a real WireGuard responder on
//! localhost: connect, fail over to another server, wait for the network,
//! stop for what only the user can fix.

use kynvpn_core::http::{Request, Response, Transport, TransportError};
use kynvpn_core::store::{MemorySecrets, Mode, Settings};
use kynvpn_core::{Api, Key, Server, Store, Token, VpnError, VpnState, VpnStatus};
use kynvpn_tunnel::{Interface, Platform, Session, Timing, TunDevice};
use pktkit::wg::{self, Handler, PacketType};
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LIST: &[u8] = include_bytes!("../../kynvpn-core/tests/data/servers.v6");
const WAIT: Duration = Duration::from_secs(10);

/// A WireGuard server on localhost that echoes, and learns its peers from
/// the fake API below.
struct WgServer {
    handler: Arc<Handler>,
    key: Key,
    port: u16,
}

impl WgServer {
    fn start() -> Arc<Self> {
        let key = Key::generate_private().unwrap();
        let handler = Handler::new(wg::Config::default().private_key(key.to_private())).unwrap();
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        let h = handler.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 65535];
            while let Ok((n, from)) = sock.recv_from(&mut buf) {
                let Ok(r) = h.process_packet(&buf[..n], &from) else {
                    continue;
                };
                if !r.response.is_empty() {
                    let _ = sock.send_to(&r.response, from);
                }
                if r.ty == PacketType::TransportData
                    && let Ok(ct) = h.encrypt(&r.data, &r.peer_key)
                {
                    let _ = sock.send_to(&ct, from);
                }
            }
        });
        Arc::new(Self { handler, key, port })
    }

    /// What addKey answers for this server, with WireGuard on `port`.
    fn grant(&self, port: u16) -> String {
        serde_json::json!({
            "status": "OK",
            "server_key": self.key.public_key().unwrap().to_base64(),
            "server_port": port,
            "server_ip": "127.0.0.1",
            "server_vip": "10.9.1.37",
            "peer_ip": "10.8.28.77/32",
            "dns_servers": ["10.0.0.243"],
        })
        .to_string()
    }
}

/// The backend: addKey registers the key with the WireGuard server, as the
/// real one does, and answers what the test says.
struct Backend {
    server: Arc<WgServer>,
    calls: AtomicUsize,
    #[allow(clippy::type_complexity)]
    answer: Box<dyn Fn(usize, &WgServer) -> Result<(u16, String), TransportError> + Send + Sync>,
}

impl Transport for Backend {
    fn send(&self, req: &Request) -> Result<Response, TransportError> {
        assert!(
            req.url.contains("/addKey?"),
            "unexpected request {}",
            req.url
        );
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let key = req
            .url
            .split("pubkey=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap();
        let key = key
            .replace("%2B", "+")
            .replace("%2F", "/")
            .replace("%3D", "=");
        self.server
            .handler
            .add_peer(key.parse::<Key>().unwrap().to_public());
        let (status, body) = (self.answer)(n, &self.server)?;
        Ok(Response {
            status,
            body: body.into_bytes(),
        })
    }
}

/// A TUN device made of channels. `None` going in is a wake-up.
struct MemTun {
    to_engine: Mutex<Receiver<Option<Vec<u8>>>>,
    wake: Mutex<Sender<Option<Vec<u8>>>>,
    from_engine: Mutex<Sender<Vec<u8>>>,
}

impl TunDevice for MemTun {
    fn read(&self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        match self.to_engine.lock().unwrap().recv() {
            Ok(Some(p)) => {
                buf[..p.len()].copy_from_slice(&p);
                Ok(Some(p.len()))
            }
            Ok(None) => Ok(None),
            Err(_) => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
    fn write(&self, packet: &[u8]) -> io::Result<()> {
        let _ = self.from_engine.lock().unwrap().send(packet.to_vec());
        Ok(())
    }
    fn wake(&self) {
        let _ = self.wake.lock().unwrap().send(None);
    }
}

/// The app's side of a device the fake platform established.
struct Device {
    send: Sender<Option<Vec<u8>>>,
    recv: Receiver<Vec<u8>>,
}

#[derive(Default)]
struct FakePlatform {
    interfaces: Mutex<Vec<Interface>>,
    devices: Mutex<Vec<Device>>,
    protected: AtomicUsize,
    statuses: Mutex<Vec<VpnStatus>>,
    refuse: Option<&'static str>,
}

impl Platform for FakePlatform {
    fn establish(&self, iface: &Interface) -> Result<Arc<dyn TunDevice>, String> {
        if let Some(why) = self.refuse {
            return Err(why.into());
        }
        self.interfaces.lock().unwrap().push(iface.clone());
        let (send, to_engine) = channel();
        let (from_engine, recv) = channel();
        self.devices.lock().unwrap().push(Device {
            send: send.clone(),
            recv,
        });
        Ok(Arc::new(MemTun {
            to_engine: Mutex::new(to_engine),
            wake: Mutex::new(send),
            from_engine: Mutex::new(from_engine),
        }))
    }
    fn protect(&self, _: &UdpSocket) -> io::Result<()> {
        self.protected.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn status(&self, status: &VpnStatus) {
        self.statuses.lock().unwrap().push(status.clone());
    }
}

impl FakePlatform {
    fn states(&self) -> Vec<VpnState> {
        self.statuses
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.state)
            .collect()
    }
}

fn no_probe(_: &Server) -> Option<Duration> {
    None
}

struct Fixture {
    store: Store,
    dir: std::path::PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kynvpn-session-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir, Arc::new(MemorySecrets::default()));
        store.set_token(&Token::new("tok")).unwrap();
        store.save_server_list(LIST).unwrap();
        Self { store, dir }
    }

    fn start(
        &self,
        platform: &Arc<FakePlatform>,
        answer: impl Fn(usize, &WgServer) -> Result<(u16, String), TransportError>
        + Send
        + Sync
        + 'static,
    ) -> (Session, Arc<Backend>) {
        let backend = Arc::new(Backend {
            server: WgServer::start(),
            calls: AtomicUsize::new(0),
            answer: Box::new(answer),
        });
        let timing = Timing {
            first_handshake: Duration::from_millis(400),
            retry_first: Duration::from_millis(50),
            retry_max: Duration::from_millis(200),
        };
        let session = Session::with(
            self.store.clone(),
            Api::new(backend.clone()),
            platform.clone(),
            timing,
            &no_probe,
        )
        .unwrap();
        assert_eq!(
            session.status().state,
            VpnState::Disconnected,
            "idle until asked"
        );
        session.connect();
        (session, backend)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn packet(tag: u8) -> Vec<u8> {
    let mut p = vec![0x45, 0, 0, 28];
    p.extend(std::iter::repeat_n(tag, 24));
    p
}

#[test]
fn connects_carries_traffic_and_stops() {
    let fx = Fixture::new("connect");
    fx.store
        .save_settings(&Settings {
            excluded_apps: vec!["com.example.bank".into()],
            ..Settings::default()
        })
        .unwrap();
    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |_, s| Ok((200, s.grant(s.port))));

    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });
    let st = session.status();
    assert_eq!(st.location.as_deref(), Some("Frankfurt"));
    assert_eq!(st.country.as_deref(), Some("DE"));
    assert!(st.since.is_some() && st.error.is_none());
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert_eq!(platform.protected.load(Ordering::SeqCst), 1);

    // The interface the OS was asked for.
    let iface = platform.interfaces.lock().unwrap()[0].clone();
    assert_eq!(iface.name, "Frankfurt");
    assert_eq!(iface.addresses, ["10.8.28.77/32".parse().unwrap()]);
    assert_eq!(iface.mtu, 1280);
    assert_eq!(iface.server.port(), backend.server.port);
    assert_eq!(iface.excluded_apps, ["com.example.bank"]);
    let json: serde_json::Value = serde_json::from_str(&iface.to_json()).unwrap();
    assert_eq!(json["addresses"][0]["addr"], "10.8.28.77");
    assert_eq!(json["addresses"][0]["bits"], 32);
    assert_eq!(json["routes"][0]["addr"], "0.0.0.0");
    assert_eq!(json["routes"][1]["addr"], "::");
    assert_eq!(json["dns"][0], "10.0.0.243");
    assert_eq!(json["server"], "127.0.0.1");

    // Traffic through it, and the counters in the status.
    {
        let devices = platform.devices.lock().unwrap();
        devices[0].send.send(Some(packet(3))).unwrap();
        assert_eq!(devices[0].recv.recv_timeout(WAIT).unwrap(), packet(3));
    }
    let st = session.status();
    assert!(st.rx_bytes > 0 && st.tx_bytes > 0, "{st:?}");

    // A network change: a new, protected socket; the session carries on.
    std::thread::sleep(Duration::from_millis(5));
    session.network_changed(true);
    wait_for("the new socket", || {
        platform.protected.load(Ordering::SeqCst) == 2
    });
    {
        let devices = platform.devices.lock().unwrap();
        devices[0].send.send(Some(packet(4))).unwrap();
        assert_eq!(devices[0].recv.recv_timeout(WAIT).unwrap(), packet(4));
    }
    assert_eq!(
        backend.calls.load(Ordering::SeqCst),
        1,
        "no new registration"
    );

    session.stop();
    let states = platform.states();
    assert_eq!(states.first(), Some(&VpnState::Connecting));
    assert_eq!(
        states[states.len() - 2..],
        [VpnState::Connected, VpnState::Disconnected]
    );
    // The device was closed with the tunnel.
    assert!(platform.devices.lock().unwrap()[0].send.send(None).is_err());
}

#[test]
fn disconnect_then_connect_again_with_other_settings() {
    let fx = Fixture::new("again");
    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |_, s| Ok((200, s.grant(s.port))));
    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });

    // Down at once, and told so.
    session.disconnect();
    assert_eq!(session.status(), VpnStatus::disconnected());
    assert_eq!(platform.states().last(), Some(&VpnState::Disconnected));
    assert!(platform.devices.lock().unwrap()[0].send.send(None).is_err());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1, "it stays down");
    session.disconnect();
    let downs = |p: &FakePlatform| {
        p.states()
            .iter()
            .filter(|s| **s == VpnState::Disconnected)
            .count()
    };
    assert_eq!(downs(&platform), 1, "said once");

    // Up again, to another location this time.
    let list = kynvpn_core::ServerList::from_signed(LIST).unwrap();
    let tokyo = list.regions.iter().find(|r| r.name == "Tokyo").unwrap();
    fx.store
        .save_settings(&Settings {
            location: Some(tokyo.id.clone()),
            ..Settings::default()
        })
        .unwrap();
    session.connect();
    assert_eq!(session.status().state, VpnState::Connecting);
    wait_for("connected again", || {
        session.status().state == VpnState::Connected
    });
    assert_eq!(session.status().location.as_deref(), Some("Tokyo"));
    assert_eq!(backend.calls.load(Ordering::SeqCst), 2);

    // Changing the settings while connected: the old tunnel stays until
    // the new one is in place, and says it is reconnecting.
    fx.store.save_settings(&Settings::default()).unwrap();
    session.connect();
    let st = session.status();
    assert_eq!(st.state, VpnState::Reconnecting);
    assert_eq!(st.location.as_deref(), Some("Tokyo"));
    wait_for("back in Frankfurt", || {
        let s = session.status();
        s.state == VpnState::Connected && s.location.as_deref() == Some("Frankfurt")
    });
    assert_eq!(platform.interfaces.lock().unwrap().len(), 3);
    assert_eq!(downs(&platform), 1, "never down in between");
    session.stop();
}

#[test]
fn a_disconnect_while_the_backend_is_slow_brings_nothing_up() {
    let fx = Fixture::new("slow");
    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |_, s| {
        std::thread::sleep(Duration::from_millis(400));
        Ok((200, s.grant(s.port)))
    });
    wait_for("the request", || backend.calls.load(Ordering::SeqCst) == 1);
    session.disconnect();
    assert_eq!(session.status().state, VpnState::Disconnected);
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        platform.interfaces.lock().unwrap().is_empty(),
        "no interface"
    );
    assert_eq!(session.status().state, VpnState::Disconnected);
    assert_eq!(platform.states().last(), Some(&VpnState::Disconnected));

    // And of a connect, a disconnect and a connect, the last one counts.
    session.connect();
    session.disconnect();
    session.connect();
    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });
    assert_eq!(platform.interfaces.lock().unwrap().len(), 1);
    session.stop();
}

#[test]
fn a_server_that_does_not_answer_is_left_for_another() {
    let fx = Fixture::new("failover");
    let platform = Arc::new(FakePlatform::default());
    // The first registration points at a port where nothing listens.
    let dead = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    let (session, backend) = fx.start(&platform, move |n, s| {
        Ok((200, s.grant(if n == 0 { dead_port } else { s.port })))
    });

    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });
    assert_eq!(backend.calls.load(Ordering::SeqCst), 2);
    // The interface was set up again for the second server.
    let ifaces = platform.interfaces.lock().unwrap();
    assert_eq!(ifaces.len(), 2);
    assert_eq!(ifaces[0].server.port(), dead_port);
    assert_eq!(ifaces[1].server.port(), backend.server.port);
    drop(ifaces);
    session.stop();
}

#[test]
fn waits_for_the_network_and_goes_on_when_it_is_back() {
    let fx = Fixture::new("offline");
    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |n, s| {
        if n < 3 {
            Err(TransportError("no route to host".into()))
        } else {
            Ok((200, s.grant(s.port)))
        }
    });
    // The first attempt tries three servers and fails.
    wait_for("the first failure", || session.status().error.is_some());
    let st = session.status();
    assert_eq!(st.state, VpnState::Connecting);
    assert!(matches!(st.error, Some(VpnError::Network(_))));

    // Told there is no network, it stops trying.
    session.network_changed(false);
    std::thread::sleep(Duration::from_millis(600));
    let calls = backend.calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        backend.calls.load(Ordering::SeqCst),
        calls,
        "no attempts while offline"
    );
    assert!(platform.interfaces.lock().unwrap().is_empty());

    session.network_changed(true);
    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });
    assert_eq!(session.status().error, None);
    session.stop();
}

#[test]
fn signed_out_is_final() {
    let fx = Fixture::new("signed-out");
    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |_, _| Ok((401, r#"{"status":"ERROR"}"#.into())));
    wait_for("failed", || session.status().state == VpnState::Failed);
    assert_eq!(session.status().error, Some(VpnError::SignedOut));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1, "not retried");
    assert!(platform.interfaces.lock().unwrap().is_empty());
    // It can be asked again (after signing in, say), and fails the same.
    session.connect();
    wait_for("the second try", || {
        backend.calls.load(Ordering::SeqCst) == 2
    });
    wait_for("failed again", || {
        session.status().state == VpnState::Failed
    });
    session.stop();
    assert_eq!(platform.states().last(), Some(&VpnState::Disconnected));
}

#[test]
fn an_interface_the_os_refuses_is_final() {
    let fx = Fixture::new("refused");
    let platform = Arc::new(FakePlatform {
        refuse: Some("not prepared"),
        ..FakePlatform::default()
    });
    let (session, _) = fx.start(&platform, |_, s| Ok((200, s.grant(s.port))));
    wait_for("failed", || session.status().state == VpnState::Failed);
    assert_eq!(
        session.status().error,
        Some(VpnError::Interface("not prepared".into()))
    );
    drop(session);
}

#[test]
fn an_imported_tunnel_connects_without_the_backend() {
    let fx = Fixture::new("imported");
    let server = WgServer::start();
    let client = Key::generate_private().unwrap();
    server
        .handler
        .add_peer(client.public_key().unwrap().to_public());
    let wg = format!(
        "[Interface]\nPrivateKey = {}\nAddress = 10.1.0.2/32\nDNS = 10.1.0.1\n\
         [Peer]\nPublicKey = {}\nEndpoint = localhost:{}\nAllowedIPs = 10.1.0.0/16\n",
        client.to_base64(),
        server.key.public_key().unwrap().to_base64(),
        server.port
    );
    fx.store.import("Office", &wg).unwrap();
    assert_eq!(fx.store.settings().mode, Mode::Imported);

    let platform = Arc::new(FakePlatform::default());
    let (session, backend) = fx.start(&platform, |_, _| panic!("no backend for an import"));
    wait_for("connected", || {
        session.status().state == VpnState::Connected
    });
    assert_eq!(session.status().location.as_deref(), Some("Office"));
    assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    let iface = platform.interfaces.lock().unwrap()[0].clone();
    assert_eq!(iface.routes, ["10.1.0.0/16".parse().unwrap()]);
    assert_eq!(iface.mtu, 1420);
    // The name was resolved outside the tunnel, IPv4 first.
    assert_eq!(
        iface.server,
        format!("127.0.0.1:{}", server.port).parse().unwrap()
    );
    session.stop();
}
