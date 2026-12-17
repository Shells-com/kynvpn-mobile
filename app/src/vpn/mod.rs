//! How the UI asks the platform's VPN service to connect, and hears back.
//!
//! The UI never runs the tunnel. On Android it is in our `VpnService`, in
//! this process but outliving the activity; on iOS in the Packet Tunnel
//! extension, another process. Either one reads what to connect to from the
//! [`Store`](kynvpn_core::Store), so connecting takes no arguments: the UI
//! saves the settings, then asks.

use kynvpn_core::VpnStatus;
use std::sync::Arc;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod ios;
mod preview;

pub use preview::Preview;

/// Called with each new status, from any thread.
pub type Observer = Box<dyn Fn(VpnStatus) + Send + Sync>;

/// An app installed on the device, for split tunnelling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub package: String,
    pub label: String,
}

/// The UI's side of the VPN service.
pub trait VpnControl: Send + Sync {
    /// Bring the tunnel up from the stored settings, asking the user's
    /// permission first if the system needs it. Called while it is up, it
    /// reconnects with the settings as they are now.
    fn connect(&self);

    fn disconnect(&self);

    /// The status as last known, with the traffic counters as they are now
    /// where that costs nothing. Where it means asking another process
    /// (iOS), the answer comes to the observer.
    fn status(&self) -> VpnStatus;

    /// Hear every status change. One observer: the UI.
    fn observe(&self, observer: Observer);

    /// The settings that live in the system's VPN configuration changed
    /// (iOS: the kill switch, on demand, local network access).
    fn settings_changed(&self) {}

    /// Open the system's VPN settings, where Android has always-on and
    /// "Block connections without VPN". `false` if this platform has none
    /// to open.
    fn open_system_settings(&self) -> bool {
        false
    }

    /// The apps that can be kept out of the tunnel; `None` where the
    /// platform doesn't do that.
    fn installed_apps(&self) -> Option<Vec<InstalledApp>> {
        None
    }
}

/// The controller for the platform being built.
pub fn platform_control(store: &kynvpn_core::Store) -> Arc<dyn VpnControl> {
    #[cfg(target_os = "android")]
    {
        let _ = store;
        Arc::new(android::AndroidVpn::new())
    }
    #[cfg(target_os = "ios")]
    {
        Arc::new(ios::IosVpn::new(store.clone()))
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        Arc::new(Preview::new(store.clone()))
    }
}
