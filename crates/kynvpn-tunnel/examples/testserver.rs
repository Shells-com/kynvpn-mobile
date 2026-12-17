//! A WireGuard server for trying the app against, with no root and no
//! account: it gives one client real Internet access through this machine,
//! by userspace NAT (pktkit's `slirp`), and prints the configuration to
//! import in the app ("Use a WireGuard file instead").
//!
//! ```sh
//! cargo run -p kynvpn-tunnel --example testserver                  # for a phone on the same network
//! cargo run -p kynvpn-tunnel --example testserver -- 10.0.2.2      # for the Android emulator
//! cargo run -p kynvpn-tunnel --example testserver -- HOST PORT > test.conf
//! ```
//!
//! `HOST` is this machine as the device reaches it (the emulator's name for
//! its host is 10.0.2.2); `PORT` is the UDP port to listen on (51820).
//! The keys are made for the run and gone with it.

use kynvpn_core::Key;
use pktkit::slirp::Stack;
use pktkit::wg::{Adapter, AdapterConfig};
use std::net::UdpSocket;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let host = args.next();
    let port: u16 = match args.next() {
        Some(p) => p.parse()?,
        None => 51820,
    };

    let server = Key::generate_private()?;
    let client = Key::generate_private()?;
    let client_addr = "10.77.0.2/32";

    let socket = UdpSocket::bind(("0.0.0.0", port))?;
    let host = match host {
        Some(h) => h,
        // The address this machine reaches the Internet from.
        None => {
            let probe = UdpSocket::bind("0.0.0.0:0")?;
            probe.connect("192.0.2.1:9")?;
            probe.local_addr()?.ip().to_string()
        }
    };

    let adapter = Adapter::new(AdapterConfig::new(
        server.to_private(),
        Stack::new(),
        "10.77.0.1/24".parse()?,
    ))?;
    let peer = client.public_key()?.to_public();
    adapter.add_peer(peer);
    adapter.set_allowed_ips(&peer, vec![client_addr.parse()?]);

    println!(
        "[Interface]\nPrivateKey = {}\nAddress = {client_addr}\nDNS = 1.1.1.1\n\n\
         [Peer]\nPublicKey = {}\nEndpoint = {host}:{port}\nAllowedIPs = 0.0.0.0/0, ::/0\n\
         PersistentKeepalive = 25",
        client.to_base64(),
        server.public_key()?.to_base64(),
    );
    eprintln!("serving on UDP port {port}; Ctrl-C to stop");
    adapter.serve(socket)?;
    Ok(())
}
