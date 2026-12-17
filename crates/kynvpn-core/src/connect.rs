//! From what the user chose to a tunnel configuration.
//!
//! This is what the VPN service runs each time it (re)connects, with or
//! without the UI: for an account, pick a server, make a fresh key, register
//! it and build the configuration from the server's answer; for an imported
//! file, read it.

use crate::api::{Api, ApiError, Token};
use crate::config::{PeerConfig, TunnelConfig};
use crate::key::Key;
use crate::regions::{Region, Server, ServerList};
use crate::routes;
use crate::status::VpnError;
use crate::store::{LIST_MAX_AGE, Mode, Settings, Store};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// The MTU for our servers: the smallest every IPv6 network carries, so the
/// tunnel also fits where the phone's own link is narrow (cellular with
/// 464XLAT, PPPoE), at a few percent of throughput elsewhere.
pub const ACCOUNT_MTU: u16 = 1280;

/// The desktop client's keepalive: keeps NAT mappings open, and makes a
/// server that went away noticed within a couple of minutes.
pub const KEEPALIVE: Duration = Duration::from_secs(25);

/// How many of a region's servers are tried before giving up for now.
const SERVER_ATTEMPTS: usize = 3;

/// A configuration ready to bring up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub config: TunnelConfig,
    /// The server's address when it is known without a lookup.
    pub endpoint: Option<SocketAddr>,
    /// What to call it: the region's name, or the imported file's.
    pub location: String,
    pub country: Option<String>,
}

/// How long a server takes to answer, or `None` if it didn't.
pub type Probe<'a> = &'a (dyn Fn(&Server) -> Option<Duration> + Sync);

/// The time a TCP connection to the server's API port takes: one round trip.
pub fn tcp_probe(server: &Server) -> Option<Duration> {
    let addr = SocketAddr::new(IpAddr::V4(server.ip), server.port);
    let start = Instant::now();
    TcpStream::connect_timeout(&addr, Duration::from_secs(2)).ok()?;
    Some(start.elapsed())
}

/// Each available region's latency, measured at once (the regions' first
/// servers, in parallel).
pub fn measure(list: &ServerList, probe: Probe) -> Vec<(String, Option<Duration>)> {
    let regions: Vec<&Region> = list.available().collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = regions
            .iter()
            .map(|r| s.spawn(move || probe(&r.servers[0])))
            .collect();
        regions
            .iter()
            .zip(handles)
            .map(|(r, h)| (r.id.clone(), h.join().ok().flatten()))
            .collect()
    })
}

/// The region to connect to: the chosen one, or for "Automatic" the one
/// that answers fastest among those the list offers for it.
pub fn choose_region<'a>(
    list: &'a ServerList,
    location: Option<&str>,
    probe: Probe,
) -> Option<&'a Region> {
    if let Some(id) = location {
        // A chosen region that left the list falls back to Automatic rather
        // than leaving the user without a VPN.
        if let Some(r) = list.available().find(|r| r.id == id) {
            return Some(r);
        }
    }
    let times = measure(list, probe);
    let time = |r: &Region| {
        times
            .iter()
            .find(|(id, _)| *id == r.id)
            .and_then(|(_, t)| *t)
    };
    let auto = || list.available().filter(|r| r.auto_region);
    auto()
        .filter_map(|r| Some((time(r)?, r)))
        .min_by_key(|(t, _)| *t)
        .map(|(_, r)| r)
        // Nothing answered the probe (it may be filtered): let the
        // registration find out.
        .or_else(|| auto().next())
        .or_else(|| list.available().next())
}

/// Build the configuration for the stored settings.
///
/// Errors say whether trying again can help: [`VpnError::Network`] is
/// transient, the others need the user.
pub fn prepare(store: &Store, api: &Api, probe: Probe) -> Result<Prepared, VpnError> {
    let settings = store.settings();
    match settings.mode {
        Mode::Imported => prepare_imported(store, &settings),
        Mode::Account => prepare_account(store, api, &settings, probe),
    }
}

fn prepare_imported(store: &Store, settings: &Settings) -> Result<Prepared, VpnError> {
    let text = store
        .imported()
        .map_err(VpnError::Network)?
        .ok_or(VpnError::NoConfig)?;
    let mut config =
        TunnelConfig::from_wg_quick(&text).map_err(|e| VpnError::BadConfig(e.to_string()))?;
    if !settings.custom_dns.is_empty() {
        config.dns = settings.custom_dns.clone();
    }
    Ok(Prepared {
        config,
        endpoint: None,
        location: settings
            .imported_name
            .clone()
            .unwrap_or_else(|| "WireGuard".into()),
        country: None,
    })
}

fn prepare_account(
    store: &Store,
    api: &Api,
    settings: &Settings,
    probe: Probe,
) -> Result<Prepared, VpnError> {
    // A secure store that can't be read (before the first unlock) is a
    // reason to try again, not to tell the user they are signed out.
    let token = store
        .token()
        .map_err(VpnError::Network)?
        .ok_or(VpnError::SignedOut)?;
    let list = server_list(store, api)?;
    let region =
        choose_region(&list, settings.location.as_deref(), probe).ok_or(VpnError::NoServers)?;

    let mut last = VpnError::NoServers;
    for server in shuffled(&region.servers).into_iter().take(SERVER_ATTEMPTS) {
        match register(api, server, &token, settings) {
            Ok(config) => {
                return Ok(Prepared {
                    endpoint: config.peer.endpoint.parse().ok(),
                    config,
                    location: region.name.clone(),
                    country: (!region.country.is_empty()).then(|| region.country.clone()),
                });
            }
            Err(ApiError::Unauthorized) => return Err(VpnError::SignedOut),
            Err(e) => last = VpnError::Network(e.to_string()),
        }
    }
    Err(last)
}

/// The cached list while it is fresh, else a new one, else the old one.
fn server_list(store: &Store, api: &Api) -> Result<ServerList, VpnError> {
    let cached = store.server_list();
    if let Some((list, age)) = &cached
        && *age < LIST_MAX_AGE
    {
        return Ok(list.clone());
    }
    match api.server_list() {
        Ok((list, raw)) => {
            let _ = store.save_server_list(&raw);
            Ok(list)
        }
        Err(e) => cached
            .map(|(list, _)| list)
            .ok_or_else(|| VpnError::Network(e.to_string())),
    }
}

/// A fresh key pair for this connection, registered with `server`.
fn register(
    api: &Api,
    server: &Server,
    token: &Token,
    settings: &Settings,
) -> Result<TunnelConfig, ApiError> {
    let private_key = Key::generate_private().map_err(|e| ApiError::Protocol(e.to_string()))?;
    let public_key = private_key
        .public_key()
        .map_err(|e| ApiError::Protocol(e.to_string()))?;
    let grant = api.add_key(server, &public_key, token)?;
    let dns = if settings.custom_dns.is_empty() {
        grant.dns.clone()
    } else {
        settings.custom_dns.clone()
    };
    // The tunnel's own private addresses stay in it with "Allow LAN".
    let mut inside: Vec<IpAddr> = dns.clone();
    inside.push(IpAddr::V4(grant.server_vip));
    Ok(TunnelConfig {
        private_key,
        addresses: vec![grant.address],
        dns,
        mtu: ACCOUNT_MTU,
        peer: PeerConfig {
            public_key: grant.server_key,
            preshared_key: None,
            endpoint: grant.endpoint.to_string(),
            allowed_ips: routes::full_tunnel(settings.allow_lan, &inside),
            persistent_keepalive: Some(KEEPALIVE),
        },
    })
}

/// The servers in a random order, to spread the load.
fn shuffled(servers: &[Server]) -> Vec<&Server> {
    let mut out: Vec<&Server> = servers.iter().collect();
    // The OS's random source, through the key generator.
    let seed = Key::generate_private()
        .map(|k| u64::from_le_bytes(k.as_bytes()[..8].try_into().expect("8 bytes")))
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let mut state = seed | 1;
    for i in (1..out.len()).rev() {
        // xorshift64: plenty for picking a server.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.swap(i, (state % (i as u64 + 1)) as usize);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testing::{Fake, GRANT, reply};
    use crate::http::TransportError;
    use crate::store::testing::TempStore;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LIVE: &[u8] = include_bytes!("../tests/data/servers.v6");

    fn no_probe(_: &Server) -> Option<Duration> {
        None
    }

    fn signed_in(tag: &str) -> TempStore {
        let t = TempStore::new(tag);
        t.store.set_token(&Token::new("tok")).unwrap();
        t.store.save_server_list(LIVE).unwrap();
        t
    }

    #[test]
    fn account_connection_from_the_servers_answer() {
        let t = signed_in("connect");
        let fake = Fake::new(|_| reply(200, GRANT));
        let api = Api::new(fake.clone());
        let p = prepare(&t.store, &api, &no_probe).unwrap();

        // Automatic with nothing answering the probe: the first auto region.
        assert_eq!(
            (p.location.as_str(), p.country.as_deref()),
            ("Frankfurt", Some("DE"))
        );
        assert_eq!(p.endpoint, Some("168.100.253.3:11908".parse().unwrap()));
        let c = &p.config;
        assert_eq!(c.addresses, ["10.8.28.77/32".parse().unwrap()]);
        assert_eq!(c.dns, ["10.0.0.243".parse::<IpAddr>().unwrap()]);
        assert_eq!(c.mtu, 1280);
        assert_eq!(c.peer.persistent_keepalive, Some(Duration::from_secs(25)));
        assert_eq!(
            c.peer.allowed_ips,
            ["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()]
        );

        // One request, to a Frankfurt server at its listed address, with the
        // public half of the key the configuration holds.
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let list = ServerList::from_signed(LIVE).unwrap();
        let server = list.regions[0]
            .servers
            .iter()
            .find(|s| seen[0].connect_to == Some(IpAddr::V4(s.ip)))
            .expect("a listed server");
        assert!(
            seen[0]
                .url
                .starts_with(&format!("https://{}:{}/addKey?", server.cn, server.port))
        );
        let sent = c
            .private_key
            .public_key()
            .unwrap()
            .to_base64()
            .replace('+', "%2B");
        let sent = sent.replace('/', "%2F").replace('=', "%3D");
        assert!(seen[0].url.contains(&format!("pubkey={sent}&pt=tok")));
    }

    #[test]
    fn a_fresh_key_for_every_connection() {
        let t = signed_in("fresh-key");
        let api = Api::new(Fake::new(|_| reply(200, GRANT)));
        let a = prepare(&t.store, &api, &no_probe).unwrap();
        let b = prepare(&t.store, &api, &no_probe).unwrap();
        assert_ne!(a.config.private_key, b.config.private_key);
    }

    #[test]
    fn settings_shape_the_configuration() {
        let t = signed_in("settings");
        let list = ServerList::from_signed(LIVE).unwrap();
        let tokyo = list.regions.iter().find(|r| r.name == "Tokyo").unwrap();
        t.store
            .save_settings(&Settings {
                location: Some(tokyo.id.clone()),
                custom_dns: vec!["9.9.9.9".parse().unwrap()],
                allow_lan: true,
                ..Settings::default()
            })
            .unwrap();
        let p = prepare(
            &t.store,
            &Api::new(Fake::new(|_| reply(200, GRANT))),
            &no_probe,
        )
        .unwrap();
        assert_eq!(p.location, "Tokyo");
        assert_eq!(p.config.dns, ["9.9.9.9".parse::<IpAddr>().unwrap()]);
        let routes = &p.config.peer.allowed_ips;
        let has = |a: &str| routes.iter().any(|r| r.contains(a.parse().unwrap()));
        assert!(has("8.8.8.8") && has("9.9.9.9"));
        assert!(!has("192.168.1.10") && !has("10.1.2.3"));
        // The server's own address in the tunnel is still reachable.
        assert!(has("10.9.1.37"));
    }

    #[test]
    fn automatic_takes_the_fastest_region() {
        let list = ServerList::from_signed(LIVE).unwrap();
        let ny = list.regions.iter().find(|r| r.name == "New York").unwrap();
        let fast_ny = |s: &Server| {
            Some(Duration::from_millis(if ny.servers[0].ip == s.ip {
                20
            } else {
                150
            }))
        };
        assert_eq!(
            choose_region(&list, None, &fast_ny).unwrap().name,
            "New York"
        );
        // A chosen region wins over the probe; one that is gone doesn't.
        let id = &list.regions[2].id;
        assert_eq!(
            choose_region(&list, Some(id), &fast_ny).unwrap().name,
            "Tokyo"
        );
        assert_eq!(
            choose_region(&list, Some("gone"), &fast_ny).unwrap().name,
            "New York"
        );
        assert!(choose_region(&ServerList::default(), None, &no_probe).is_none());
        let times = measure(&list, &fast_ny);
        assert_eq!(times.len(), 3);
        assert_eq!(times[1], (ny.id.clone(), Some(Duration::from_millis(20))));
    }

    #[test]
    fn a_dead_server_is_skipped_and_a_refused_token_stops() {
        let t = signed_in("retry");
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let api = Api::new(Fake::new(move |_| {
            if n.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(TransportError("timed out".into()))
            } else {
                reply(200, GRANT)
            }
        }));
        assert!(prepare(&t.store, &api, &no_probe).is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let fake = Fake::new(|_| reply(401, r#"{"status":"ERROR"}"#));
        let api = Api::new(fake.clone());
        assert_eq!(prepare(&t.store, &api, &no_probe), Err(VpnError::SignedOut));
        assert_eq!(
            fake.seen.lock().unwrap().len(),
            1,
            "no point asking other servers"
        );

        let fake = Fake::new(|_| Err(TransportError("offline".into())));
        let api = Api::new(fake.clone());
        assert!(matches!(
            prepare(&t.store, &api, &no_probe),
            Err(VpnError::Network(_))
        ));
        assert_eq!(fake.seen.lock().unwrap().len(), SERVER_ATTEMPTS);
    }

    #[test]
    fn without_a_token_or_a_list() {
        let t = TempStore::new("no-token");
        let api = Api::new(Fake::new(|_| reply(200, GRANT)));
        assert_eq!(prepare(&t.store, &api, &no_probe), Err(VpnError::SignedOut));

        // Signed in, no cached list: it is fetched, verified and cached.
        t.store.set_token(&Token::new("tok")).unwrap();
        let api = Api::new(Fake::new(|r| {
            if r.url.ends_with("/vpninfo/servers/v6") {
                Ok(crate::http::Response {
                    status: 200,
                    body: LIVE.to_vec(),
                })
            } else {
                reply(200, GRANT)
            }
        }));
        assert!(prepare(&t.store, &api, &no_probe).is_ok());
        assert!(t.store.server_list().is_some());

        // No list and no network.
        let t = TempStore::new("no-list");
        t.store.set_token(&Token::new("tok")).unwrap();
        let api = Api::new(Fake::new(|_| Err(TransportError("offline".into()))));
        assert!(matches!(
            prepare(&t.store, &api, &no_probe),
            Err(VpnError::Network(_))
        ));
    }

    #[test]
    fn imported_configuration() {
        let t = TempStore::new("imported");
        let api = Api::new(Fake::new(|_| {
            panic!("an imported tunnel asks the API nothing")
        }));
        t.store
            .save_settings(&Settings {
                mode: Mode::Imported,
                ..Settings::default()
            })
            .unwrap();
        assert_eq!(prepare(&t.store, &api, &no_probe), Err(VpnError::NoConfig));

        let wg = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\n\
            Address = 10.64.0.2/32\nDNS = 10.64.0.1\nMTU = 1400\n[Peer]\n\
            PublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\n\
            Endpoint = vpn.example.net:51820\nAllowedIPs = 10.0.0.0/8\n";
        t.store.import("Office", wg).unwrap();
        let p = prepare(&t.store, &api, &no_probe).unwrap();
        assert_eq!(
            (p.location.as_str(), p.endpoint, p.country),
            ("Office", None, None)
        );
        // The file's own routes, MTU and DNS: it is the user's tunnel.
        assert_eq!(p.config.mtu, 1400);
        assert_eq!(p.config.peer.allowed_ips, ["10.0.0.0/8".parse().unwrap()]);
        assert_eq!(p.config.dns, ["10.64.0.1".parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn shuffle_keeps_every_server() {
        let list = ServerList::from_signed(LIVE).unwrap();
        let servers = &list.regions[0].servers;
        let mut seen_orders = std::collections::HashSet::new();
        for _ in 0..20 {
            let s = shuffled(servers);
            assert_eq!(s.len(), servers.len());
            assert!(servers.iter().all(|x| s.contains(&x)));
            seen_orders.insert(s.iter().map(|x| x.ip).collect::<Vec<_>>());
        }
        assert!(seen_orders.len() > 1);
        assert!(shuffled(&[]).is_empty());
    }
}
