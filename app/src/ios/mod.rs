//! The iOS side: the Objective-C runtime, by hand.
//!
//! - [`objc`]: messages, strings, arrays, blocks.
//! - [`provider`]: the Packet Tunnel extension's principal class, where the
//!   tunnel runs (a process of its own, `PlugIns/Tunnel.appex`).
//!
//! The app's half, which asks the system to start and stop that extension,
//! is `vpn/ios.rs`.

#[macro_use]
pub(crate) mod objc;
pub mod provider;

/// The extension's bundle identifier: the app's, a dot, its name in lower
/// case (`[[package.metadata.stipple.ios.extension]]` in Cargo.toml).
pub const TUNNEL_BUNDLE_ID: &str = "com.kynvpn.app.tunnel";
