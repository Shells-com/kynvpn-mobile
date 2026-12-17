//! The Kyn VPN account API and the servers' key registration, as the
//! desktop client uses them.
//!
//! - `POST …/Network/VPN:apiV2?resource=/token` `{username, password}` → a token;
//! - `GET …?resource=/account`, `Authorization: Token …` → the plan;
//! - `POST …?resource=/expire_token` → signs the token out;
//! - `GET https://ip.kynvpn.com/vpninfo/servers/v6` → the signed server list;
//! - `GET https://<server>:<port>/addKey?pubkey=…&pt=<token>` on a VPN
//!   server → our address in the tunnel and the server's key.

use crate::http::{Request, Response, Transport, TransportError};
use crate::key::Key;
use crate::regions::{ListError, Server, ServerList};
use pktkit::IpPrefix;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Where the API lives. Production unless a test says otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// `https://ws.atonline.com/_rest/`
    pub rest: String,
    /// `https://ip.kynvpn.com/`
    pub lists: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            rest: "https://ws.atonline.com/_rest/".into(),
            lists: "https://ip.kynvpn.com/".into(),
        }
    }
}

/// An account token. `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(..)")
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ApiError {
    /// Wrong user name or password, or a token that is no longer valid.
    #[error("not authorized")]
    Unauthorized,
    /// No answer: offline, a timeout, TLS.
    #[error("network: {0}")]
    Network(String),
    /// An HTTP status we don't expect.
    #[error("the server answered {0}")]
    Status(u16),
    /// An answer we can't read.
    #[error("unexpected answer: {0}")]
    Protocol(String),
    #[error(transparent)]
    List(#[from] ListError),
}

impl From<TransportError> for ApiError {
    fn from(e: TransportError) -> Self {
        ApiError::Network(e.0)
    }
}

impl ApiError {
    /// Worth trying again later (or on another server) as it is.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            ApiError::Network(_) | ApiError::Status(500..=599 | 429)
        )
    }
}

/// What the account screen shows. Every field but the name may be missing
/// from the API's answer; they default as in the desktop client.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub plan: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub recurring: bool,
    #[serde(default)]
    pub days_remaining: i64,
    /// Seconds since the epoch.
    #[serde(default, deserialize_with = "number_as_i64")]
    pub expiration_time: i64,
    #[serde(default)]
    pub expire_alert: bool,
    #[serde(default)]
    pub renew_url: String,
}

/// The API sends whole numbers, but as JSON numbers they may arrive as floats.
fn number_as_i64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let v = serde_json::Number::deserialize(d)?;
    Ok(v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .unwrap_or(0))
}

/// A server's answer to our key: everything the tunnel needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyGrant {
    pub server_key: Key,
    /// Where WireGuard is, over UDP.
    pub endpoint: SocketAddr,
    /// Our address in the tunnel.
    pub address: IpPrefix,
    /// The server's address in the tunnel.
    pub server_vip: Ipv4Addr,
    pub dns: Vec<IpAddr>,
}

#[derive(Clone)]
pub struct Api {
    transport: Arc<dyn Transport>,
    endpoints: Endpoints,
}

impl Api {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self::with_endpoints(transport, Endpoints::default())
    }

    pub fn with_endpoints(transport: Arc<dyn Transport>, endpoints: Endpoints) -> Self {
        Self {
            transport,
            endpoints,
        }
    }

    fn v2(&self, resource: &str) -> String {
        format!(
            "{}Network/VPN:apiV2?resource=/{resource}",
            self.endpoints.rest
        )
    }

    fn authed(req: Request, token: &Token) -> Request {
        req.header("Authorization", &format!("Token {}", token.as_str()))
    }

    /// 200 or an error; 401 is [`ApiError::Unauthorized`].
    fn ok(resp: Response) -> Result<Response, ApiError> {
        match resp.status {
            200 => Ok(resp),
            401 | 403 => Err(ApiError::Unauthorized),
            s => Err(ApiError::Status(s)),
        }
    }

    fn json<T: for<'de> Deserialize<'de>>(resp: &Response) -> Result<T, ApiError> {
        serde_json::from_slice(&resp.body).map_err(|e| ApiError::Protocol(e.to_string()))
    }

    /// Exchange a user name and password for a token.
    pub fn login(&self, username: &str, password: &str) -> Result<Token, ApiError> {
        #[derive(Deserialize)]
        struct Answer {
            token: String,
        }
        let body = serde_json::json!({ "username": username, "password": password });
        let resp = Self::ok(
            self.transport
                .send(&Request::post_json(self.v2("token"), &body))?,
        )?;
        let a: Answer = Self::json(&resp)?;
        if a.token.is_empty() {
            return Err(ApiError::Protocol("empty token".into()));
        }
        Ok(Token(a.token))
    }

    pub fn account(&self, token: &Token) -> Result<Account, ApiError> {
        let req = Self::authed(Request::get(self.v2("account")), token);
        Self::json(&Self::ok(self.transport.send(&req)?)?)
    }

    /// Invalidate the token on the server. A token already invalid is fine.
    pub fn logout(&self, token: &Token) -> Result<(), ApiError> {
        let req = Self::authed(
            Request::post_json(self.v2("expire_token"), &serde_json::json!({})),
            token,
        );
        match Self::ok(self.transport.send(&req)?) {
            Ok(_) | Err(ApiError::Unauthorized) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The server list, verified, and the bytes it came as (to cache: they
    /// verify again when read back).
    pub fn server_list(&self) -> Result<(ServerList, Vec<u8>), ApiError> {
        let url = format!("{}vpninfo/servers/v6", self.endpoints.lists);
        let resp = self.transport.send(&Request::get(url))?;
        if resp.status != 200 {
            return Err(ApiError::Status(resp.status));
        }
        let list = ServerList::from_signed(&resp.body)?;
        Ok((list, resp.body))
    }

    /// Register `public_key` with `server` and get the tunnel's parameters.
    ///
    /// The server is reached at its address from the signed list, and must
    /// present a certificate for its name there.
    pub fn add_key(
        &self,
        server: &Server,
        public_key: &Key,
        token: &Token,
    ) -> Result<KeyGrant, ApiError> {
        let url = format!(
            "https://{}:{}/addKey?pubkey={}&pt={}",
            server.cn,
            server.port,
            percent_encode(&public_key.to_base64()),
            percent_encode(token.as_str()),
        );
        let req = Request::get(url)
            .connect_to(IpAddr::V4(server.ip))
            .timeout(Duration::from_secs(10));
        let resp = self.transport.send(&req)?;
        // The server says why in JSON also on an error status.
        let answer: serde_json::Value = match serde_json::from_slice(&resp.body) {
            Ok(v) => v,
            Err(_) => {
                return Err(Self::ok(resp)
                    .err()
                    .unwrap_or(ApiError::Protocol("not JSON".into())));
            }
        };
        if answer["status"] != "OK" {
            return Err(match resp.status {
                401 | 403 => ApiError::Unauthorized,
                200 => ApiError::Protocol(format!(
                    "key refused: {}",
                    answer["message"].as_str().unwrap_or("no reason given")
                )),
                s => ApiError::Status(s),
            });
        }
        parse_grant(&answer).map_err(ApiError::Protocol)
    }
}

/// The checks the desktop client's `WireguardMethod::parseAuthResult` makes.
fn parse_grant(a: &serde_json::Value) -> Result<KeyGrant, String> {
    let text = |k: &str| a[k].as_str().ok_or_else(|| format!("missing {k}"));
    let server_key: Key = text("server_key")?
        .parse()
        .map_err(|e| format!("server_key: {e}"))?;
    let port = a["server_port"]
        .as_u64()
        .filter(|p| (1..=65535).contains(p))
        .ok_or("bad server_port")? as u16;
    let server_ip: Ipv4Addr = text("server_ip")?.parse().map_err(|_| "bad server_ip")?;
    let server_vip: Ipv4Addr = text("server_vip")?.parse().map_err(|_| "bad server_vip")?;
    let peer_ip = text("peer_ip")?;
    let address: IpPrefix = peer_ip.parse().map_err(|_| "bad peer_ip")?;
    if !peer_ip.contains('/') || !address.addr().is_ipv4() || address.bits() == 0 {
        return Err("bad peer_ip".into());
    }
    let dns = a["dns_servers"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|v| v.as_str()?.parse().ok())
                .collect::<Vec<IpAddr>>()
        })
        .unwrap_or_default();
    Ok(KeyGrant {
        server_key,
        endpoint: SocketAddr::new(IpAddr::V4(server_ip), port),
        address,
        server_vip,
        dns,
    })
}

/// Percent-encode everything but RFC 3986's unreserved characters.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::Mutex;

    /// A transport that answers from a closure and keeps what it was asked.
    pub struct Fake {
        pub seen: Mutex<Vec<Request>>,
        #[allow(clippy::type_complexity)]
        answer: Box<dyn Fn(&Request) -> Result<Response, TransportError> + Send + Sync>,
    }

    impl Fake {
        pub fn new(
            answer: impl Fn(&Request) -> Result<Response, TransportError> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                seen: Mutex::new(Vec::new()),
                answer: Box::new(answer),
            })
        }
    }

    impl Transport for Fake {
        fn send(&self, req: &Request) -> Result<Response, TransportError> {
            self.seen.lock().unwrap().push(req.clone());
            (self.answer)(req)
        }
    }

    pub fn reply(status: u16, body: &str) -> Result<Response, TransportError> {
        Ok(Response {
            status,
            body: body.as_bytes().to_vec(),
        })
    }

    /// What a production server answered to addKey (keys are public ones).
    pub const GRANT: &str = r#"{"dns_servers":["10.0.0.243"],"peer_ip":"10.8.28.77/32",
        "peer_pubkey":"HE3BMb2Cgz1TvP5tPDKgQ41ckrGnKFYeCItVtS0Wn0M=","server_ip":"168.100.253.3",
        "server_key":"lpgd2bzGhJwggeq1dimOwuakoG6OW4DEwSQoHudSU3E=","server_port":11908,
        "server_vip":"10.9.1.37","status":"OK"}"#;
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn server() -> Server {
        Server {
            ip: Ipv4Addr::new(168, 100, 253, 3),
            port: 11908,
            cn: "de01-02.shellsnet.com".into(),
        }
    }

    #[test]
    fn login_account_logout() {
        let fake = Fake::new(|r| {
            let res = r.url.split("resource=/").nth(1).unwrap_or("");
            let auth = r
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Token t0k");
            match (r.method, res) {
                ("POST", "token") => {
                    let b: serde_json::Value =
                        serde_json::from_slice(r.body.as_ref().unwrap()).unwrap();
                    if b["username"] == "me" && b["password"] == "pw" {
                        reply(200, r#"{"token":"t0k"}"#)
                    } else {
                        reply(401, r#"{"result":"error"}"#)
                    }
                }
                ("GET", "account") if auth => reply(
                    200,
                    r#"{"plan":"monthly","active":true,"days_remaining":364891,
                        "expiration_time":33324102000.0,"username":"me@example.com","new":1}"#,
                ),
                ("POST", "expire_token") if auth => reply(200, r#"{"status":"success"}"#),
                _ => reply(401, "{}"),
            }
        });
        let api = Api::new(fake.clone());
        assert_eq!(api.login("me", "bad"), Err(ApiError::Unauthorized));
        let token = api.login("me", "pw").unwrap();
        assert_eq!(token.as_str(), "t0k");
        assert_eq!(format!("{token:?}"), "Token(..)");

        let acct = api.account(&token).unwrap();
        assert_eq!(acct.username, "me@example.com");
        assert_eq!(acct.plan, "monthly");
        assert!(acct.active && !acct.expired);
        assert_eq!(acct.expiration_time, 33_324_102_000);
        assert_eq!(api.account(&Token::new("old")), Err(ApiError::Unauthorized));

        assert_eq!(api.logout(&token), Ok(()));
        // Signing out a token the server no longer knows is not a failure.
        assert_eq!(api.logout(&Token::new("old")), Ok(()));

        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            seen[0].url,
            "https://ws.atonline.com/_rest/Network/VPN:apiV2?resource=/token"
        );
        assert!(seen.iter().all(|r| r.connect_to.is_none()));
    }

    #[test]
    fn add_key_goes_to_the_listed_address_and_reads_the_grant() {
        let fake = Fake::new(|_| reply(200, GRANT));
        let api = Api::new(fake.clone());
        let key: Key = "HE3BMb2Cgz1TvP5tPDKgQ41ckrGnKFYeCItVtS0Wn0M="
            .parse()
            .unwrap();
        let grant = api.add_key(&server(), &key, &Token::new("a+b/c=")).unwrap();
        assert_eq!(grant.endpoint, "168.100.253.3:11908".parse().unwrap());
        assert_eq!(grant.address, "10.8.28.77/32".parse().unwrap());
        assert_eq!(grant.server_vip, Ipv4Addr::new(10, 9, 1, 37));
        assert_eq!(grant.dns, ["10.0.0.243".parse::<IpAddr>().unwrap()]);
        assert_eq!(
            grant.server_key.to_base64(),
            "lpgd2bzGhJwggeq1dimOwuakoG6OW4DEwSQoHudSU3E="
        );

        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            seen[0].url,
            "https://de01-02.shellsnet.com:11908/addKey\
             ?pubkey=HE3BMb2Cgz1TvP5tPDKgQ41ckrGnKFYeCItVtS0Wn0M%3D&pt=a%2Bb%2Fc%3D"
        );
        assert_eq!(seen[0].connect_to, Some("168.100.253.3".parse().unwrap()));
    }

    #[test]
    fn add_key_failures() {
        let key = Key::from_bytes([1; 32]);
        let call = |status: u16, body: &'static str| {
            Api::new(Fake::new(move |_| reply(status, body))).add_key(
                &server(),
                &key,
                &Token::new("t"),
            )
        };
        assert_eq!(
            call(401, r#"{"status":"ERROR","message":"bad token"}"#),
            Err(ApiError::Unauthorized)
        );
        assert!(matches!(
            call(200, r#"{"status":"ERROR","message":"full"}"#),
            Err(ApiError::Protocol(m)) if m.contains("full")
        ));
        assert_eq!(call(502, "<html>"), Err(ApiError::Status(502)));
        assert!(matches!(call(200, "<html>"), Err(ApiError::Protocol(_))));
        for (field, bad) in [
            ("\"server_port\":11908", "\"server_port\":0"),
            ("\"server_port\":11908", "\"server_port\":70000"),
            ("10.8.28.77/32", "10.8.28.77"),
            ("10.8.28.77/32", "fd00::2/128"),
            ("168.100.253.3", "example.com"),
            ("10.9.1.37", ""),
            ("lpgd2bzGhJwggeq1dimOwuakoG6OW4DEwSQoHudSU3E=", "AAAA"),
        ] {
            let body: &'static str = GRANT.replace(field, bad).leak();
            assert!(
                matches!(call(200, body), Err(ApiError::Protocol(_))),
                "{bad}"
            );
        }
        let offline = Api::new(Fake::new(|_| Err(TransportError("no route".into()))));
        let e = offline
            .add_key(&server(), &key, &Token::new("t"))
            .unwrap_err();
        assert!(e.is_transient());
        assert!(!ApiError::Unauthorized.is_transient());
        assert!(ApiError::Status(503).is_transient());
        assert!(!ApiError::Status(404).is_transient());
    }

    #[test]
    fn server_list_is_verified() {
        let live = include_bytes!("../tests/data/servers.v6");
        let api = Api::new(Fake::new(|r| {
            assert_eq!(r.url, "https://ip.kynvpn.com/vpninfo/servers/v6");
            Ok(Response {
                status: 200,
                body: live.to_vec(),
            })
        }));
        let (list, raw) = api.server_list().unwrap();
        assert_eq!(list.regions.len(), 3);
        assert_eq!(raw, live);

        let api = Api::new(Fake::new(|_| reply(200, r#"{"regions":[]}"#)));
        assert_eq!(
            api.server_list().unwrap_err(),
            ApiError::List(ListError::Unsigned)
        );
    }

    #[test]
    fn https_only() {
        let e = crate::http::Https
            .send(&Request::get("http://example.com/"))
            .unwrap_err();
        assert!(e.0.contains("https"));
    }
}
