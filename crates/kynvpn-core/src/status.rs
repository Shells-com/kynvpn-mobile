//! The tunnel's state as the user sees it, shared by the VPN service (which
//! decides it) and the UI (which shows it).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VpnState {
    #[default]
    Disconnected,
    /// Asking the user to allow the VPN, registering the key, or waiting
    /// for the first handshake.
    Connecting,
    Connected,
    /// The tunnel is up but the server stopped answering, or there is no
    /// network; traffic is held in the tunnel while we get it back.
    Reconnecting,
    /// It can't connect and has stopped trying; see [`VpnStatus::error`].
    Failed,
}

/// Why the tunnel is not coming up. The UI has a sentence for each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub enum VpnError {
    /// No account token, or the server no longer takes it.
    SignedOut,
    /// Nothing to connect with: no account and no imported configuration.
    NoConfig,
    /// The imported configuration can't be used.
    BadConfig(String),
    /// The chosen location has no server to offer.
    NoServers,
    /// The user didn't allow the VPN.
    PermissionDenied,
    /// The network: nothing answers.
    Network(String),
    /// The OS refused the tunnel interface, or took it away.
    Interface(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnStatus {
    pub state: VpnState,
    /// Set with `Failed`; with `Reconnecting` and `Connecting`, what the
    /// last attempt ran into.
    #[serde(default)]
    pub error: Option<VpnError>,
    /// The location's name ("Frankfurt"), or the imported configuration's.
    #[serde(default)]
    pub location: Option<String>,
    /// ISO 3166-1 alpha-2 of the location, when it is one of ours.
    #[serde(default)]
    pub country: Option<String>,
    /// Seconds since the epoch at which the tunnel last became connected.
    #[serde(default)]
    pub since: Option<u64>,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
}

impl VpnStatus {
    pub fn disconnected() -> Self {
        Self::default()
    }

    pub fn failed(error: VpnError) -> Self {
        Self {
            state: VpnState::Failed,
            error: Some(error),
            ..Self::default()
        }
    }

    /// The VPN is on or coming on: what the main switch shows as "on".
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            VpnState::Connecting | VpnState::Connected | VpnState::Reconnecting
        )
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("status serializes")
    }

    pub fn from_json(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip() {
        let s = VpnStatus {
            state: VpnState::Reconnecting,
            error: Some(VpnError::Network("timed out".into())),
            location: Some("Tokyo".into()),
            country: Some("JP".into()),
            since: Some(1_800_000_000),
            rx_bytes: 1,
            tx_bytes: 2,
        };
        assert_eq!(VpnStatus::from_json(&s.to_json()), Some(s.clone()));
        assert!(s.is_active());
        assert!(!VpnStatus::failed(VpnError::SignedOut).is_active());
        // Fields added later default.
        let old = VpnStatus::from_json(r#"{"state":"connected"}"#).unwrap();
        assert_eq!(old.state, VpnState::Connected);
        assert_eq!(VpnStatus::from_json("nonsense"), None);
        assert_eq!(
            serde_json::to_string(&VpnError::SignedOut).unwrap(),
            r#"{"kind":"signed_out"}"#
        );
    }
}
