//! The kynvpn WireGuard engine.
//!
//! [`Tunnel`] drives pktkit's sans-I/O [`pktkit::wg::Handler`] between a
//! [`TunDevice`] (the OS's side of the VPN) and a UDP socket (the server's
//! side). The platform layer owns both ends:
//!
//! - **Android**: `VpnService.Builder.establish()` gives the TUN fd
//!   ([`FdTun`]); the UDP socket is created here and passed to
//!   `VpnService.protect()` before [`Tunnel::start`], so its packets don't
//!   loop back into the tunnel.
//! - **iOS**: the Packet Tunnel extension's `packetFlow`, or its utun fd
//!   ([`FdTun`] with [`FdTun::with_af_header`]); sockets made inside the
//!   extension aren't routed into its own tunnel.
//!
//! When the network changes (Wi-Fi to cellular), the platform layer makes a
//! new socket and calls [`Tunnel::rebind`]; the WireGuard session survives.

//!
//! The engine is Unix only (it waits with `poll(2)`), which is every
//! platform the tunnel runs on.

#![cfg(unix)]

mod engine;
mod log;
mod reject;
pub mod session;
mod tun;
mod wake;

pub use engine::{Stats, Tunnel, TunnelError, TunnelEvent, bind_socket_for, resolve_endpoint};
pub use log::set_logger;
pub use session::{Interface, Platform, Session, Timing};
pub use tun::FdTun;
pub use wake::{Ready, Waker};

use std::io;

/// The OS's side of the tunnel: whole IP packets, one per call.
pub trait TunDevice: Send + Sync + 'static {
    /// Read one packet into `buf`, waiting for it. `Ok(None)` when
    /// [`wake`](Self::wake) was called instead; `Ok(Some(0))` when there was
    /// nothing after all.
    fn read(&self, buf: &mut [u8]) -> io::Result<Option<usize>>;

    /// Write one packet.
    fn write(&self, packet: &[u8]) -> io::Result<()>;

    /// Make a [`read`](Self::read) that is waiting, or the next one, return
    /// `Ok(None)`: the engine is stopping.
    fn wake(&self);
}
