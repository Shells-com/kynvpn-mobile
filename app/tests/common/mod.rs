//! What the UI tests share: a fake backend, and the app driven without a
//! window.
#![allow(dead_code)]

use kynvpn::i18n::t;
use kynvpn::model::{Services, State};
use kynvpn::vpn::Preview;
use kynvpn_core::http::{Request, Response, Transport, TransportError};
use kynvpn_core::store::MemorySecrets;
use kynvpn_core::{Api, Store};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use stipple::prelude::*;

const LIST: &[u8] = include_bytes!("../../../crates/kynvpn-core/tests/data/servers.v6");

pub const WG: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\n\
    Address = 10.64.0.2/32\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\n\
    Endpoint = vpn.example.net:51820\nAllowedIPs = 0.0.0.0/0\n";

/// The account API, with one account.
struct Backend;

impl Transport for Backend {
    fn send(&self, req: &Request) -> Result<Response, TransportError> {
        let ok = |body: &str| {
            Ok(Response {
                status: 200,
                body: body.as_bytes().to_vec(),
            })
        };
        let authed = req
            .headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v == "Token good-token");
        if req.url.ends_with("resource=/token") {
            let body: serde_json::Value =
                serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
            if body["username"] == "me@example.com" && body["password"] == "hunter2" {
                return ok(r#"{"token":"good-token"}"#);
            }
        } else if req.url.ends_with("resource=/account") && authed {
            return ok(
                r#"{"username":"me@example.com","plan":"monthly","active":true,
                "days_remaining":27,"expiration_time":1800000000}"#,
            );
        } else if req.url.ends_with("resource=/expire_token") {
            return ok("{}");
        } else if req.url.ends_with("/vpninfo/servers/v6") {
            return Ok(Response {
                status: 200,
                body: LIST.to_vec(),
            });
        }
        Ok(Response {
            status: 401,
            body: b"{}".to_vec(),
        })
    }
}

pub struct Harness {
    pub app: App<State>,
    pub svc: Arc<Services>,
    dir: PathBuf,
    shots: Option<PathBuf>,
    shot: usize,
}

impl Harness {
    /// The app in English, whatever the machine's language is.
    pub fn new(tag: &str) -> Self {
        Self::in_language(tag, "en")
    }

    /// The app as a user whose language is `language` gets it. The strings
    /// are the process's: tests in different languages can't share one.
    pub fn in_language(tag: &str, language: &str) -> Self {
        kynvpn::i18n::set_languages(&[language]);
        stipple::anim::set_reduced_motion(Some(true));
        let dir = std::env::temp_dir().join(format!("kynvpn-ui-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir, Arc::new(MemorySecrets::default()));
        let svc = Arc::new(Services {
            vpn: Arc::new(Preview::with_delay(
                store.clone(),
                Duration::from_millis(30),
            )),
            api: Api::new(Arc::new(Backend)),
            // No network in tests: Tokyo's servers are the 168.100.244.x ones.
            probe: |server| {
                let near = server.ip.octets()[2] == 244;
                Some(Duration::from_millis(if near { 12 } else { 140 }))
            },
            store,
        });
        let shots = std::env::var_os("KYNVPN_SCREENSHOTS").map(|d| PathBuf::from(d).join(tag));
        if let Some(d) = &shots {
            std::fs::create_dir_all(d).unwrap();
        }
        Self {
            app: kynvpn::app_with_theme(
                svc.clone(),
                Theme::light().layout_direction(LayoutDirection::for_language(language)),
            ),
            svc,
            dir,
            shots,
            shot: 0,
        }
    }

    /// Let background work come back until `done` says so.
    pub fn until(&mut self, what: &str, done: impl Fn(&State) -> bool) {
        let start = Instant::now();
        loop {
            self.app.run_pending();
            if done(self.app.state()) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn shot(&mut self, name: &str) {
        self.shot += 1;
        let frame = self.app.render_once();
        if let Some(dir) = &self.shots {
            frame
                .save_png(dir.join(format!("{:02}-{name}.png", self.shot)))
                .unwrap();
        }
    }

    /// Click what a screen reader would call `name`, scrolling it into
    /// the middle of the window first if it is further down the page.
    pub fn click(&mut self, role: Role, name: &str) {
        let Some(node) = self.app.find(role, name) else {
            self.dump();
            panic!("nothing to click: {role:?} {name:?}");
        };
        let y = node.bounds.center().y;
        if y > 600.0 {
            self.app.hover_at(Point::new(195.0, 400.0));
            self.app.scroll_by(y - 380.0);
        }
        assert!(
            self.app.click(role, name),
            "the click on {role:?} {name:?} did nothing"
        );
        self.app.run_pending();
    }

    #[allow(dead_code)]
    pub fn dump(&mut self) {
        fn walk(n: &stipple::core::AccessNode, depth: usize) {
            eprintln!(
                "{}{:?} {:?} ph={:?}",
                "  ".repeat(depth),
                n.role,
                n.name,
                n.placeholder
            );
            for c in &n.children {
                walk(c, depth + 1);
            }
        }
        if let Some(t) = self.app.accessibility_tree() {
            walk(&t, 0);
        }
    }

    /// Nothing drawn reaches past the sides of the window: text that
    /// should have wrapped, a row too wide for a phone.
    pub fn fits(&mut self, what: &str) {
        fn walk(n: &stipple::core::AccessNode, what: &str) {
            let (left, right) = (n.bounds.origin.x, n.bounds.origin.x + n.bounds.width());
            assert!(
                left >= -0.5 && right <= 390.5,
                "{what}: {:?} {:?} spans {left:.0} to {right:.0} of a window 390 wide",
                n.role,
                n.name
            );
            for c in &n.children {
                walk(c, what);
            }
        }
        /// The texts shown, each once: a text laid out in pieces is one.
        fn texts<'a>(
            n: &'a stipple::core::AccessNode,
            out: &mut Vec<&'a stipple::core::AccessNode>,
        ) {
            if n.role == Role::Text && !n.name.trim().is_empty() {
                out.push(n);
                return;
            }
            for c in &n.children {
                texts(c, out);
            }
        }
        self.app.render_once();
        let tree = self.app.accessibility_tree().expect("a tree");
        walk(&tree, what);
        // Nor is one text drawn over another: a line that wrapped in a
        // box measured for one line.
        let mut shown = Vec::new();
        texts(&tree, &mut shown);
        for (i, a) in shown.iter().enumerate() {
            for b in &shown[i + 1..] {
                let (ra, rb) = (a.bounds, b.bounds);
                let across = (ra.origin.x + ra.width()).min(rb.origin.x + rb.width())
                    - ra.origin.x.max(rb.origin.x);
                let down = (ra.origin.y + ra.height()).min(rb.origin.y + rb.height())
                    - ra.origin.y.max(rb.origin.y);
                assert!(
                    across <= 1.0 || down <= 1.0,
                    "{what}: {:?} and {:?} overlap",
                    a.name,
                    b.name
                );
            }
        }
    }

    pub fn sees(&mut self, text: &str) -> bool {
        self.app.find_text(text).is_some()
    }

    pub fn sign_in(&mut self) {
        self.click(Role::TextField, &t("signin.username"));
        self.app.type_text("me@example.com");
        self.click(Role::PasswordField, &t("signin.password"));
        self.app.type_text("hunter2");
        self.click(Role::Button, &t("signin.submit"));
        self.until("signed in", |s| s.signed_in && !s.signing_in);
        self.until("regions measured", |s| {
            !s.loading_regions && !s.regions.is_empty()
        });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
