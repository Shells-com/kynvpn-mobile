//! The one HTTP call the client makes, behind a trait so the API code can be
//! tested without a network.

use std::net::IpAddr;
use std::time::Duration;

/// A request with a small JSON body or none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Connect to this address instead of resolving the URL's host. The
    /// certificate is still checked against the host name: VPN servers are
    /// reached by the address in the signed server list, so no DNS answer
    /// decides where the account token goes.
    pub connect_to: Option<IpAddr>,
    pub timeout: Duration,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: "GET",
            url: url.into(),
            headers: Vec::new(),
            body: None,
            connect_to: None,
            timeout: Duration::from_secs(20),
        }
    }

    pub fn post_json(url: impl Into<String>, body: &serde_json::Value) -> Self {
        let mut r = Self::get(url);
        r.method = "POST";
        r.body = Some(body.to_string().into_bytes());
        r.header("Content-Type", "application/json")
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn connect_to(mut self, ip: IpAddr) -> Self {
        self.connect_to = Some(ip);
        self
    }

    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// The request didn't get an HTTP answer: no network, a timeout, a
/// certificate that doesn't verify. The text is for a log, not the user.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TransportError(pub String);

pub trait Transport: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response, TransportError>;
}

/// HTTPS through rsurl, certificates verified against its built-in roots.
#[derive(Clone, Copy, Debug, Default)]
pub struct Https;

/// What the servers see. ip.kynvpn.com refuses some default agents.
const USER_AGENT: &str = concat!("kynvpn-mobile/", env!("CARGO_PKG_VERSION"));

impl Transport for Https {
    fn send(&self, req: &Request) -> Result<Response, TransportError> {
        let err = |e: rsurl::Error| TransportError(e.to_string());
        let url = rsurl::Url::parse(&req.url).map_err(err)?;
        if url.scheme != "https" {
            // Tokens and keys never go out in the clear.
            return Err(TransportError("only https is allowed".into()));
        }
        let mut r = rsurl::Request::new(req.method, &req.url)
            .map_err(err)?
            .header("User-Agent", USER_AGENT)
            .follow_redirects(false)
            .connect_timeout(req.timeout.min(Duration::from_secs(10)))
            .max_time(req.timeout);
        for (k, v) in &req.headers {
            r = r.header(k, v);
        }
        if let Some(body) = &req.body {
            r = r.body(body.clone());
        }
        if let Some(ip) = req.connect_to {
            r = r.resolve_addr(&url.host, url.port, ip);
        }
        let resp = r.send().map_err(err)?;
        Ok(Response {
            status: resp.status,
            body: resp.body,
        })
    }
}
