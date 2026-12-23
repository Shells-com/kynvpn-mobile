//! Linux, as root: the engine on a real TUN device against the kernel's
//! WireGuard, with the system's own TCP/IP on both sides.
//!
//! ```sh
//! sudo -E env "PATH=$PATH" cargo test -p kynvpn-tunnel --test linux_tun -- --ignored
//! ```
//!
//! The kernel's WireGuard interface is made here and moved into a network
//! namespace: its UDP socket stays where it was made (on localhost, where
//! the engine reaches it), and its inside is the namespace's only network,
//! which nothing reaches except through the tunnel. `ping` and a TCP
//! connection then cross the engine as an app's traffic does on a phone.
//!
//! Needs `ip` (iproute2), `wg` (wireguard-tools), `ping` and `python3`.

#![cfg(target_os = "linux")]

use kynvpn_core::{Key, PeerConfig, TunnelConfig};
use kynvpn_tunnel::{FdTun, Tunnel, TunnelEvent, bind_socket_for};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NETNS: &str = "kyn-test";
const WG: &str = "kyn-wg";
const TUN: &str = "kyn-tun";
const PORT: u16 = 51877;
const SERVER: &str = "10.99.0.1";
const CLIENT: &str = "10.99.0.2";
const MTU: u16 = 1420;

fn sh(line: &str) {
    let status = Command::new("sh")
        .args(["-ec", line])
        .status()
        .unwrap_or_else(|e| panic!("{line}: {e}"));
    assert!(status.success(), "`{line}` failed: {status}");
}

/// Takes the namespace (and the WireGuard interface in it) and the echo
/// server away again, also when the test fails.
struct Cleanup(Option<Child>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = Command::new("ip").args(["netns", "del", NETNS]).status();
        let _ = Command::new("ip").args(["link", "del", WG]).status();
    }
}

/// A TUN device named [`TUN`], without the packet information header.
fn open_tun() -> OwnedFd {
    const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
    const IFF_TUN: libc::c_short = 0x0001;
    const IFF_NO_PI: libc::c_short = 0x1000;
    // struct ifreq: the name, then a union whose first member here is the
    // flags.
    #[repr(C)]
    struct IfReq {
        name: [u8; libc::IFNAMSIZ],
        flags: libc::c_short,
        pad: [u8; 22],
    }
    let fd = unsafe { libc::open(c"/dev/net/tun".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    assert!(fd >= 0, "/dev/net/tun: {}", std::io::Error::last_os_error());
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut req = IfReq {
        name: [0; libc::IFNAMSIZ],
        flags: IFF_TUN | IFF_NO_PI,
        pad: [0; 22],
    };
    req.name[..TUN.len()].copy_from_slice(TUN.as_bytes());
    let r = unsafe { libc::ioctl(fd.as_raw_fd(), TUNSETIFF as _, &mut req) };
    assert!(r >= 0, "TUNSETIFF: {}", std::io::Error::last_os_error());
    fd
}

/// A TCP server in the namespace that sends back what it receives.
fn echo_server() -> Child {
    let script = format!(
        "import socket\n\
         s = socket.socket()\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         s.bind(('{SERVER}', 7777))\n\
         s.listen(1)\n\
         print('ready', flush=True)\n\
         c, _ = s.accept()\n\
         while True:\n\
         \x20   d = c.recv(65536)\n\
         \x20   if not d:\n\
         \x20       break\n\
         \x20   c.sendall(d)\n\
         c.close()\n"
    );
    let mut child = Command::new("ip")
        .args(["netns", "exec", NETNS, "python3", "-c", &script])
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 in the namespace");
    // Listening before anything connects.
    let mut ready = [0u8; 6];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .expect("the echo server starts");
    child
}

#[test]
#[ignore = "needs root, a TUN device and the kernel's WireGuard"]
fn ping_and_tcp_through_the_kernels_wireguard() {
    assert_eq!(unsafe { libc::geteuid() }, 0, "run this test as root");
    let server_key = Key::generate_private().unwrap();
    let client_key = Key::generate_private().unwrap();

    // Left over from a run that was killed.
    let _ = Command::new("ip").args(["netns", "del", NETNS]).status();
    let _ = Command::new("ip").args(["link", "del", WG]).status();
    let mut cleanup = Cleanup(None);

    let key_file = std::env::temp_dir().join(format!("kyn-test-{}.key", std::process::id()));
    std::fs::write(&key_file, server_key.to_base64()).unwrap();
    sh(&format!("ip netns add {NETNS}"));
    sh(&format!("ip link add {WG} type wireguard"));
    sh(&format!(
        "wg set {WG} listen-port {PORT} private-key {} peer {} allowed-ips {CLIENT}/32",
        key_file.display(),
        client_key.public_key().unwrap().to_base64()
    ));
    let _ = std::fs::remove_file(&key_file);
    sh(&format!("ip link set {WG} netns {NETNS}"));
    sh(&format!("ip -n {NETNS} addr add {SERVER}/24 dev {WG}"));
    sh(&format!("ip -n {NETNS} link set {WG} mtu {MTU} up"));
    sh(&format!("ip -n {NETNS} link set lo up"));

    let tun = open_tun();
    sh(&format!("ip addr add {CLIENT}/32 dev {TUN}"));
    sh(&format!("ip link set {TUN} mtu {MTU} up"));
    sh(&format!("ip route add {SERVER}/32 dev {TUN}"));

    let endpoint: SocketAddr = format!("127.0.0.1:{PORT}").parse().unwrap();
    let cfg = TunnelConfig {
        private_key: client_key,
        addresses: vec![format!("{CLIENT}/32").parse().unwrap()],
        dns: vec![],
        mtu: MTU,
        peer: PeerConfig {
            public_key: server_key.public_key().unwrap(),
            preshared_key: None,
            endpoint: endpoint.to_string(),
            allowed_ips: vec!["0.0.0.0/0".parse().unwrap()],
            persistent_keepalive: None,
        },
    };
    let (events_tx, events) = channel();
    let events_tx = Mutex::new(events_tx);
    let tunnel = Tunnel::start(
        &cfg,
        endpoint,
        Arc::new(FdTun::new(tun).unwrap()),
        bind_socket_for(&endpoint).unwrap(),
        move |e| {
            let _ = events_tx.lock().unwrap().send(e);
        },
    )
    .unwrap();
    assert_eq!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        TunnelEvent::HandshakeComplete
    );

    // ICMP both ways, including a packet as large as the tunnel carries.
    sh(&format!("ping -c 3 -i 0.2 -W 2 {SERVER} > /dev/null"));
    sh(&format!(
        "ping -c 2 -i 0.2 -W 2 -M do -s {} {SERVER} > /dev/null",
        MTU - 28
    ));

    // TCP: a few megabytes there and back, intact.
    cleanup.0 = Some(echo_server());
    const TOTAL: usize = 8 << 20;
    let data: Vec<u8> = (0..TOTAL)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3])
        .collect();
    let mut stream = TcpStream::connect_timeout(
        &format!("{SERVER}:7777").parse().unwrap(),
        Duration::from_secs(5),
    )
    .expect("TCP through the tunnel");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let started = Instant::now();
    let mut writer = stream.try_clone().unwrap();
    let sent = data.clone();
    let writing = std::thread::spawn(move || {
        writer.write_all(&sent).unwrap();
        writer.shutdown(std::net::Shutdown::Write).unwrap();
    });
    let mut back = Vec::with_capacity(TOTAL);
    stream.read_to_end(&mut back).expect("the echo comes back");
    writing.join().unwrap();
    assert_eq!(back.len(), TOTAL);
    assert!(back == data, "what came back isn't what was sent");
    let took = started.elapsed();
    println!(
        "{} MiB each way in {took:?} ({:.0} Mbit/s)",
        TOTAL >> 20,
        (2 * TOTAL * 8) as f64 / took.as_secs_f64() / 1e6
    );

    let stats = tunnel.stats();
    assert!(stats.rx_bytes as usize > TOTAL, "{stats:?}");
    assert!(stats.tx_bytes as usize > TOTAL, "{stats:?}");
    assert!(stats.last_handshake.is_some());
    assert!(tunnel.is_connected());
    tunnel.stop();
}
