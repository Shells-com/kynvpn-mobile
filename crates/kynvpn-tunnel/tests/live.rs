//! The engine against a production server, with the backend's test token:
//! register a key and complete a handshake. No TUN device and no
//! privileges: the "device" is a pair of channels, and the one packet sent
//! is made by hand.
//!
//! The servers answer the test account's handshakes but carry none of its
//! traffic (the reference wireguard-go client gets none either), so the DNS
//! query sent at the end is only reported, not required to be answered. To
//! see traffic go through, use `examples/testserver.rs`. Not run by default:
//!
//! ```sh
//! cargo test -p kynvpn-tunnel --test live -- --ignored --nocapture
//! ```

use kynvpn_core::http::{Https, Request, Transport};
use kynvpn_core::store::{MemorySecrets, Store};
use kynvpn_core::{Api, Token, connect};
use kynvpn_tunnel::{TunDevice, Tunnel, TunnelEvent, bind_socket_for};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

fn checksum(data: &[u8]) -> u16 {
    let mut sum = 0u32;
    for pair in data.chunks(2) {
        sum += u16::from_be_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An IPv4 UDP packet carrying a DNS query for `name`'s A records.
fn dns_query(src: Ipv4Addr, dst: Ipv4Addr, name: &str) -> Vec<u8> {
    let mut dns = vec![0x4b, 0x59, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        dns.push(label.len() as u8);
        dns.extend(label.as_bytes());
    }
    dns.extend([0, 0, 1, 0, 1]);

    let udp_len = 8 + dns.len();
    let total = 20 + udp_len;
    let mut p = vec![0x45, 0];
    p.extend((total as u16).to_be_bytes());
    p.extend([0, 0, 0x40, 0, 64, 17, 0, 0]);
    p.extend(src.octets());
    p.extend(dst.octets());
    let sum = checksum(&p);
    p[10..12].copy_from_slice(&sum.to_be_bytes());
    p.extend(40000u16.to_be_bytes());
    p.extend(53u16.to_be_bytes());
    p.extend((udp_len as u16).to_be_bytes());
    p.extend([0, 0]); // no UDP checksum: optional over IPv4
    p.extend(dns);
    p
}

#[test]
#[ignore = "talks to the production API and a production VPN server"]
fn a_handshake_completes_with_a_production_server() {
    let resp = Https
        .send(&Request::get(
            "https://ws.atonline.com/_special/rest/Network/VPN/Token:test",
        ))
        .expect("the token endpoint answers");
    let v: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
    let token = Token::new(v["data"]["token"].as_str().expect("a token"));

    let dir = std::env::temp_dir().join(format!("kynvpn-live-tunnel-{}", std::process::id()));
    let store = Store::new(&dir, Arc::new(MemorySecrets::default()));
    store.set_token(&token).unwrap();
    let api = Api::new(Arc::new(Https));
    let p = connect::prepare(&store, &api, &connect::tcp_probe).unwrap();
    let endpoint = p.endpoint.unwrap();
    println!(
        "{} at {endpoint}, we are {:?}",
        p.location, p.config.addresses
    );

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
        &p.config,
        endpoint,
        tun,
        bind_socket_for(&endpoint).unwrap(),
        move |e| {
            let _ = ev_tx.lock().unwrap().send(e);
        },
    )
    .unwrap();
    assert_eq!(
        events.recv_timeout(Duration::from_secs(10)).unwrap(),
        TunnelEvent::HandshakeComplete
    );

    let IpAddr::V4(us) = p.config.addresses[0].addr() else {
        panic!("an IPv4 address");
    };
    let IpAddr::V4(dns) = p.config.dns[0] else {
        panic!("an IPv4 DNS server");
    };
    assert!(tunnel.is_connected());
    let stats = tunnel.stats();
    assert!(stats.last_handshake.is_some());
    assert!(stats.rx_bytes >= 92, "the handshake response: {stats:?}");

    to_engine
        .send(Some(dns_query(us, dns, "www.kynvpn.com")))
        .unwrap();
    match from_engine.recv_timeout(Duration::from_secs(5)) {
        Ok(answer) => {
            println!("{} bytes back through the tunnel", answer.len());
            assert_eq!(answer[0] >> 4, 4);
            assert_eq!(&answer[12..16], &dns.octets(), "from the DNS server");
            assert_eq!(&answer[16..20], &us.octets(), "to us");
        }
        Err(_) => println!("no traffic for the test account (as expected)"),
    }
    tunnel.stop();
    let _ = std::fs::remove_dir_all(dir);
}
