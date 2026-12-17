//! Platform-neutral kynvpn client logic.
//!
//! Nothing here touches a TUN device or the UI: it is the model the app shows
//! and the tunnel runs from, so it builds and tests on any host.
//!
//! - [`key`]: WireGuard keys (base64 in and out, generation, public from private).
//! - [`config`]: one tunnel's configuration, and a `wg-quick` parser for
//!   configurations the user imports.
//! - [`http`], [`api`], [`regions`]: the Kyn VPN account API, the signed
//!   server list, and key registration with a VPN server.
//! - [`store`]: settings, caches and secrets kept between runs.
//! - [`connect`]: from the stored choices to a configuration to bring up.
//! - [`routes`]: which addresses go into the tunnel.
//! - [`status`]: the tunnel's state as the service reports it to the UI.

pub mod api;
pub mod config;
pub mod connect;
pub mod http;
pub mod key;
pub mod regions;
pub mod routes;
pub mod status;
pub mod store;

pub use api::{Account, Api, ApiError, KeyGrant, Token};
pub use config::{ConfigError, PeerConfig, TunnelConfig};
pub use key::{Key, KeyError};
pub use regions::{Region, Server, ServerList};
pub use status::{VpnError, VpnState, VpnStatus};
pub use store::{Mode, Secrets, Settings, Store};
