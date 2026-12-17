//! The engine against a real WireGuard responder (pktkit's Handler) on
//! localhost: handshake, packets both ways, counters, a rebind, and a server
//! that only appears later.

use kynvpn_core::{Key, PeerConfig, TunnelConfig};
use kynvpn_tunnel::{TunDevice, Tunnel, TunnelEvent, bind_socket_for, resolve_endpoint};
use pktkit::wg::{self, Handler, PacketType};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A TUN device made of two channels. `None` on the inbound one is a wake-up.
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

/// A fake IPv4 packet: the engine doesn't parse them, only the OS does.
fn packet(tag: u8) -> Vec<u8> {
    let mut p = vec![0x45, 0, 0, 28];
    p.extend(std::iter::repeat_n(tag, 24));
    p
}

/// A server on `sock` that echoes every transport packet back to its sender.
fn echo_server(sock: UdpSocket, key: &Key, client: &Key) {
    let server = Handler::new(wg::Config::default().private_key(key.to_private())).unwrap();
    let client_pub = client.public_key().unwrap().to_public();
    server.add_peer(client_pub);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 65535];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            let Ok(r) = server.process_packet(&buf[..n], &from) else {
                continue;
            };
            if !r.response.is_empty() {
                sock.send_to(&r.response, from).unwrap();
            }
            if r.ty == PacketType::TransportData {
                let ct = server.encrypt(&r.data, &client_pub).unwrap();
                sock.send_to(&ct, from).unwrap();
            }
        }
    });
}

struct Client {
    tunnel: Tunnel,
    to_engine: Sender<Option<Vec<u8>>>,
    from_engine: Receiver<Vec<u8>>,
    events: Receiver<TunnelEvent>,
}

fn client(client_key: Key, server_key: &Key, endpoint: SocketAddr) -> Client {
    let cfg = TunnelConfig {
        private_key: client_key,
        addresses: vec!["10.0.0.2/32".parse().unwrap()],
        dns: vec![],
        mtu: 1420,
        peer: PeerConfig {
            public_key: server_key.public_key().unwrap(),
            preshared_key: None,
            endpoint: endpoint.to_string(),
            allowed_ips: vec!["0.0.0.0/0".parse().unwrap()],
            persistent_keepalive: None,
        },
    };
    let (to_engine, to_engine_rx) = channel();
    let (from_engine_tx, from_engine) = channel();
    let tun = Arc::new(MemTun {
        to_engine: Mutex::new(to_engine_rx),
        wake: Mutex::new(to_engine.clone()),
        from_engine: Mutex::new(from_engine_tx),
    });
    let (ev_tx, events) = channel();
    let ev_tx = Mutex::new(ev_tx);
    let tunnel = Tunnel::start(
        &cfg,
        endpoint,
        tun,
        bind_socket_for(&endpoint).unwrap(),
        move |e| {
            let _ = ev_tx.lock().unwrap().send(e);
        },
    )
    .unwrap();
    Client {
        tunnel,
        to_engine,
        from_engine,
        events,
    }
}

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn handshake_traffic_and_rebind() {
    let server_key = Key::generate_private().unwrap();
    let client_key = Key::generate_private().unwrap();
    let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let endpoint = server_sock.local_addr().unwrap();
    echo_server(server_sock, &server_key, &client_key);

    let c = client(client_key, &server_key, endpoint);
    assert_eq!(c.tunnel.endpoint(), endpoint);

    // Sent before the handshake completes: held, then delivered.
    c.to_engine.send(Some(packet(1))).unwrap();
    assert_eq!(
        c.events.recv_timeout(WAIT).unwrap(),
        TunnelEvent::HandshakeComplete
    );
    assert_eq!(c.from_engine.recv_timeout(WAIT).unwrap(), packet(1));
    assert!(c.tunnel.is_connected());

    // A network change: new socket, same session.
    c.tunnel
        .rebind(UdpSocket::bind("127.0.0.1:0").unwrap())
        .unwrap();
    c.to_engine.send(Some(packet(2))).unwrap();
    assert_eq!(c.from_engine.recv_timeout(WAIT).unwrap(), packet(2));

    // The tunnel has no IPv6 address: an IPv6 packet is answered at once
    // with "no route", and never reaches the server.
    let before = c.tunnel.stats().tx_bytes;
    let mut v6 = vec![0x60, 0, 0, 0, 0, 8, 17, 64];
    v6.extend([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
    v6.extend([
        0x26, 0x06, 0x47, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x11,
    ]);
    v6.extend([0; 8]);
    c.to_engine.send(Some(v6.clone())).unwrap();
    let reply = c.from_engine.recv_timeout(WAIT).unwrap();
    assert_eq!(
        (reply[0] >> 4, reply[6], reply[40], reply[41]),
        (6, 58, 1, 0)
    );
    assert_eq!(&reply[24..40], &v6[8..24], "back to the sender");
    assert_eq!(&reply[48..], &v6[..]);
    assert_eq!(c.tunnel.stats().tx_bytes, before);

    // Counters are WireGuard messages, handshake included, as `wg show` has
    // them: more than the two 28-byte packets each way.
    let s = c.tunnel.stats();
    assert!(s.tx_bytes > 56, "{s:?}");
    assert!(s.rx_bytes > 56, "{s:?}");
    assert!(s.last_handshake.is_some());

    // Stopping returns although every thread is blocked with no timeout.
    c.tunnel.stop();
}

/// The server isn't there when the tunnel starts: the timer thread, which
/// sleeps until the handler's deadline rather than ticking, must retry the
/// handshake (5 s later) and deliver what was queued.
#[test]
fn handshake_is_retried_until_the_server_answers() {
    let server_key = Key::generate_private().unwrap();
    let client_key = Key::generate_private().unwrap();
    // Reserve the port, with nothing reading it yet.
    let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let endpoint = server_sock.local_addr().unwrap();

    let c = client(client_key.clone(), &server_key, endpoint);
    c.to_engine.send(Some(packet(7))).unwrap();
    assert!(c.events.recv_timeout(Duration::from_secs(1)).is_err());
    assert!(!c.tunnel.is_connected());

    // Throw away the first initiation, then serve.
    let mut buf = [0u8; 2048];
    server_sock.set_read_timeout(Some(WAIT)).unwrap();
    let (n, _) = server_sock.recv_from(&mut buf).unwrap();
    assert_eq!(n, 148, "a handshake initiation");
    server_sock.set_read_timeout(None).unwrap();
    echo_server(server_sock, &server_key, &client_key);

    assert_eq!(
        c.events.recv_timeout(Duration::from_secs(12)).unwrap(),
        TunnelEvent::HandshakeComplete
    );
    assert_eq!(c.from_engine.recv_timeout(WAIT).unwrap(), packet(7));
    drop(c.tunnel);
}

/// The network changes while the first handshake is on its way, and its
/// answer is lost with the old network. A new handshake leaves from the new
/// socket at once, rather than five seconds later when the timers would
/// retry.
#[test]
fn a_new_socket_during_the_handshake_handshakes_again_at_once() {
    let server_key = Key::generate_private().unwrap();
    let client_key = Key::generate_private().unwrap();
    let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let endpoint = server_sock.local_addr().unwrap();

    // A server whose first answer never arrives.
    let server = Handler::new(wg::Config::default().private_key(server_key.to_private())).unwrap();
    let client_pub = client_key.public_key().unwrap().to_public();
    server.add_peer(client_pub);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 65535];
        let mut lost = false;
        while let Ok((n, from)) = server_sock.recv_from(&mut buf) {
            let Ok(r) = server.process_packet(&buf[..n], &from) else {
                continue;
            };
            if !lost {
                lost = true;
                continue;
            }
            if !r.response.is_empty() {
                server_sock.send_to(&r.response, from).unwrap();
            }
            if r.ty == PacketType::TransportData {
                let ct = server.encrypt(&r.data, &client_pub).unwrap();
                server_sock.send_to(&ct, from).unwrap();
            }
        }
    });

    let c = client(client_key, &server_key, endpoint);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!c.tunnel.is_connected());
    c.tunnel
        .rebind(UdpSocket::bind("127.0.0.1:0").unwrap())
        .unwrap();
    assert_eq!(
        c.events.recv_timeout(Duration::from_secs(2)).unwrap(),
        TunnelEvent::HandshakeComplete
    );
    c.to_engine.send(Some(packet(9))).unwrap();
    assert_eq!(c.from_engine.recv_timeout(WAIT).unwrap(), packet(9));
}

#[test]
fn resolves_endpoints() {
    assert_eq!(
        resolve_endpoint("127.0.0.1:51820").unwrap(),
        "127.0.0.1:51820".parse().unwrap()
    );
    assert_eq!(
        resolve_endpoint("[::1]:51820").unwrap(),
        "[::1]:51820".parse().unwrap()
    );
    // "localhost" has both families on most hosts; IPv4 is preferred.
    assert!(resolve_endpoint("localhost:1").unwrap().is_ipv4());
    assert!(resolve_endpoint("no-port.invalid").is_err());
    assert!(resolve_endpoint("name.invalid:51820").is_err());
}
