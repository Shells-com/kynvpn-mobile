//! The server list: the regions and their WireGuard servers, as
//! `https://ip.kynvpn.com/vpninfo/servers/v6` serves it, signed.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use purecrypto::ec::{Ed25519PublicKey, Ed25519Signature};
use serde::Deserialize;
use std::net::Ipv4Addr;

/// The Ed25519 key the server list is signed with: the desktop client's
/// `Environment::defaultRegionsListPublicKey`, as its X.509
/// `SubjectPublicKeyInfo` in base64 (the PEM's body).
const LIST_KEY_SPKI: &str = "MCowBQYDK2VwAyEAfV8dO/W/wYJI1Sq/lQdVexyYpOcMZvvKZEqFM1p99sE=";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ListError {
    #[error("the server list is not signed")]
    Unsigned,
    #[error("the server list's signature does not verify")]
    BadSignature,
    #[error("the server list can't be read: {0}")]
    Format(String),
}

/// A place to connect to, with its servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub id: String,
    pub name: String,
    /// ISO 3166-1 alpha-2, upper case.
    pub country: String,
    /// Whether "Automatic" may choose it.
    pub auto_region: bool,
    /// A region served from somewhere else than where it says it is.
    pub geo: bool,
    pub offline: bool,
    pub servers: Vec<Server>,
}

/// One WireGuard server. Its key registration (`addKey`) answers over HTTPS
/// on `port`, with a certificate for `cn`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub cn: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerList {
    pub regions: Vec<Region>,
}

#[derive(Deserialize)]
struct RawList {
    #[serde(default)]
    groups: RawGroups,
    regions: Vec<RawRegion>,
}

#[derive(Deserialize, Default)]
struct RawGroups {
    #[serde(default)]
    wg: Vec<RawGroup>,
}

#[derive(Deserialize)]
struct RawGroup {
    #[serde(default)]
    ports: Vec<u16>,
}

#[derive(Deserialize)]
struct RawRegion {
    id: String,
    name: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    auto_region: bool,
    #[serde(default)]
    geo: bool,
    #[serde(default)]
    offline: bool,
    #[serde(default)]
    servers: RawServers,
}

#[derive(Deserialize, Default)]
struct RawServers {
    #[serde(default)]
    wg: Vec<RawServer>,
}

#[derive(Deserialize)]
struct RawServer {
    ip: String,
    #[serde(default)]
    port: Option<u16>,
    cn: String,
}

impl ServerList {
    /// Verify and read what the list endpoint served: the JSON document,
    /// then its Ed25519 signature in base64.
    ///
    /// A list that doesn't verify is never used: it decides which addresses
    /// the account token is sent to.
    pub fn from_signed(data: &[u8]) -> Result<Self, ListError> {
        Self::from_signed_with(data, &list_key())
    }

    fn from_signed_with(data: &[u8], key: &[u8; 32]) -> Result<Self, ListError> {
        // The signature follows the document's last '}' (base64 has none).
        let end = data
            .iter()
            .rposition(|&b| b == b'}')
            .ok_or(ListError::Unsigned)?;
        let (body, sig) = data.split_at(end + 1);
        let sig: Vec<u8> = sig
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        if sig.is_empty() {
            return Err(ListError::Unsigned);
        }
        let sig: [u8; 64] = STANDARD
            .decode(&sig)
            .ok()
            .and_then(|s| s.try_into().ok())
            .ok_or(ListError::BadSignature)?;
        Ed25519PublicKey::from_bytes(*key)
            .verify(body, &Ed25519Signature::from_bytes(sig))
            .map_err(|_| ListError::BadSignature)?;
        Self::from_json(body)
    }

    /// Read the JSON document alone. Only for a document already verified.
    fn from_json(body: &[u8]) -> Result<Self, ListError> {
        let raw: RawList =
            serde_json::from_slice(body).map_err(|e| ListError::Format(e.to_string()))?;
        let default_port = raw.groups.wg.first().and_then(|g| g.ports.first()).copied();
        let regions = raw
            .regions
            .into_iter()
            .map(|r| Region {
                servers: r
                    .servers
                    .wg
                    .into_iter()
                    .filter_map(|s| {
                        Some(Server {
                            ip: s.ip.parse().ok()?,
                            port: s.port.or(default_port).filter(|p| *p != 0)?,
                            cn: (!s.cn.is_empty()).then_some(s.cn)?,
                        })
                    })
                    .collect(),
                id: r.id,
                name: r.name,
                country: r.country.to_ascii_uppercase(),
                auto_region: r.auto_region,
                geo: r.geo,
                offline: r.offline,
            })
            .collect();
        Ok(Self { regions })
    }

    pub fn region(&self, id: &str) -> Option<&Region> {
        self.regions.iter().find(|r| r.id == id)
    }

    /// The regions that can be connected to, in the list's order.
    pub fn available(&self) -> impl Iterator<Item = &Region> {
        self.regions
            .iter()
            .filter(|r| !r.offline && !r.servers.is_empty())
    }
}

fn list_key() -> [u8; 32] {
    let spki = STANDARD.decode(LIST_KEY_SPKI).expect("constant");
    // An Ed25519 SubjectPublicKeyInfo is a 12-byte header and the key.
    spki[spki.len() - 32..].try_into().expect("constant")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The production list as served on 2026-12-17.
    const LIVE: &[u8] = include_bytes!("../tests/data/servers.v6");

    #[test]
    fn verifies_and_reads_the_production_list() {
        let list = ServerList::from_signed(LIVE).unwrap();
        assert_eq!(list.regions.len(), 3);
        let fra = &list.regions[0];
        assert_eq!(
            (fra.name.as_str(), fra.country.as_str()),
            ("Frankfurt", "DE")
        );
        assert!(fra.auto_region && !fra.offline);
        assert_eq!(fra.servers.len(), 10);
        assert_eq!(fra.servers[0].ip, Ipv4Addr::new(168, 100, 253, 3));
        assert_eq!(fra.servers[0].port, 11908);
        assert_eq!(fra.servers[0].cn, "de01-02.shellsnet.com");
        assert_eq!(list.available().count(), 3);
        assert!(list.region(&fra.id).is_some());
        assert!(list.region("nowhere").is_none());
    }

    #[test]
    fn refuses_a_list_that_was_changed_or_is_unsigned() {
        // One address changed, signature kept.
        let text = String::from_utf8(LIVE.to_vec()).unwrap();
        let forged = text.replacen("168.100.253.3", "203.0.113.66", 1);
        assert_ne!(forged, text);
        assert_eq!(
            ServerList::from_signed(forged.as_bytes()),
            Err(ListError::BadSignature)
        );

        let end = LIVE.iter().rposition(|&b| b == b'}').unwrap();
        assert_eq!(
            ServerList::from_signed(&LIVE[..=end]),
            Err(ListError::Unsigned)
        );
        let mut junk = LIVE[..=end].to_vec();
        junk.extend(b"\n\nnot-base64!\n");
        assert_eq!(ServerList::from_signed(&junk), Err(ListError::BadSignature));
        assert_eq!(ServerList::from_signed(b"hello"), Err(ListError::Unsigned));

        // Signed by someone else.
        assert_eq!(
            ServerList::from_signed_with(LIVE, &[7; 32]),
            Err(ListError::BadSignature)
        );
    }

    #[test]
    fn reads_ports_from_the_group_and_skips_unusable_servers() {
        let json = br#"{"groups":{"wg":[{"name":"wireguard","ports":[1337]}]},
            "regions":[{"id":"a","name":"A","country":"jp","servers":{"wg":[
              {"ip":"192.0.2.1","cn":"a1"},
              {"ip":"192.0.2.2","port":2000,"cn":"a2"},
              {"ip":"not-an-ip","cn":"a3"},
              {"ip":"192.0.2.4","cn":""}]}},
             {"id":"b","name":"B","offline":true,"servers":{"wg":[{"ip":"192.0.2.9","cn":"b"}]}},
             {"id":"c","name":"C"}]}"#;
        let list = ServerList::from_json(json).unwrap();
        let a = list.region("a").unwrap();
        assert_eq!(a.country, "JP");
        assert_eq!(
            a.servers.iter().map(|s| s.port).collect::<Vec<_>>(),
            [1337, 2000]
        );
        // Offline, and without servers: listed, not available.
        assert_eq!(list.regions.len(), 3);
        assert_eq!(
            list.available().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["a"]
        );
        assert!(matches!(
            ServerList::from_json(b"[]"),
            Err(ListError::Format(_))
        ));
    }
}
