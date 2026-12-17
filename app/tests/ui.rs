//! The app driven without a window, against a fake backend and the pretend
//! tunnel: sign in, connect, choose a location, change settings, import a
//! WireGuard file, sign out.
//!
//! Set `KYNVPN_SCREENSHOTS=dir` to keep a PNG of each screen.

use kynvpn::model::{Page, Services, State};
use kynvpn::vpn::Preview;
use kynvpn_core::http::{Request, Response, Transport, TransportError};
use kynvpn_core::store::{MemorySecrets, Mode};
use kynvpn_core::{Api, Store, VpnState};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use stipple::prelude::*;

const LIST: &[u8] = include_bytes!("../../crates/kynvpn-core/tests/data/servers.v6");

const WG: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\n\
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

struct Harness {
    app: App<State>,
    svc: Arc<Services>,
    dir: PathBuf,
    shots: Option<PathBuf>,
    shot: usize,
}

impl Harness {
    fn new(tag: &str) -> Self {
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
            app: kynvpn::app_with_theme(svc.clone(), Theme::light()),
            svc,
            dir,
            shots,
            shot: 0,
        }
    }

    /// Let background work come back until `done` says so.
    fn until(&mut self, what: &str, done: impl Fn(&State) -> bool) {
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

    fn shot(&mut self, name: &str) {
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
    fn click(&mut self, role: Role, name: &str) {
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
    fn dump(&mut self) {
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

    fn sees(&mut self, text: &str) -> bool {
        self.app.find_text(text).is_some()
    }

    fn sign_in(&mut self) {
        self.click(Role::TextField, "Email or username");
        self.app.type_text("me@example.com");
        self.click(Role::PasswordField, "Password");
        self.app.type_text("hunter2");
        self.click(Role::Button, "Sign in");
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

#[test]
fn sign_in_connect_choose_a_location_and_sign_out() {
    let mut h = Harness::new("account");
    assert!(h.app.state().needs_sign_in());
    assert!(h.sees("Sign in with your Kyn VPN account."));
    h.shot("sign-in");

    // Nothing typed, then the wrong password.
    h.click(Role::Button, "Sign in");
    assert!(h.sees("Enter your email and your password."));
    h.click(Role::TextField, "Email or username");
    h.app.type_text("me@example.com");
    h.click(Role::PasswordField, "Password");
    h.app.type_text("wrong");
    h.click(Role::Button, "Sign in");
    h.until("refused", |s| !s.signing_in);
    assert!(h.sees("That email or password isn't right."));
    assert!(!h.app.state().signed_in);
    h.shot("sign-in-refused");

    // The right one (the fields keep what was typed: clear the password).
    h.app.state_mut().password.clear();
    h.app.state_mut().username.clear();
    h.sign_in();
    assert!(h.app.state().password.is_empty(), "the password isn't kept");
    assert_eq!(h.svc.store.token().unwrap().unwrap().as_str(), "good-token");
    assert_eq!(h.app.state().account.as_ref().unwrap().plan, "monthly");
    assert!(h.sees("Not connected"));
    assert!(h.app.find(Role::Button, "Location, Automatic").is_some());
    h.shot("home");

    // Connect: connecting, then connected to the automatic region.
    h.click(Role::Button, "Connect");
    assert!(h.app.state().status.is_active());
    h.until("connected", |s| s.status.state == VpnState::Connected);
    assert!(h.sees("Connected to Frankfurt"));
    assert!(
        h.app
            .find(Role::Button, "Location, Automatic (Frankfurt)")
            .is_some()
    );
    assert!(h.app.find(Role::Button, "Disconnect").is_some());
    h.shot("connected");

    // Choose Tokyo: the settings change and the tunnel reconnects there.
    h.click(Role::Button, "Location, Automatic (Frankfurt)");
    assert_eq!(*h.app.state().nav.top(), Page::Locations);
    h.until("regions", |s| !s.loading_regions);
    h.shot("locations");
    h.click(Role::Button, "Add Tokyo to favourites");
    assert!(h.sees("Favourites"));
    assert!(h.app.find(Role::Button, "Frankfurt, 140 ms").is_some());
    h.shot("locations-favourite");
    h.click(Role::Button, "Tokyo, 12 ms");
    assert_eq!(*h.app.state().nav.top(), Page::Home);
    let id = h.svc.store.settings().location.expect("a location saved");
    assert_eq!(
        h.svc
            .store
            .server_list()
            .unwrap()
            .0
            .region(&id)
            .unwrap()
            .name,
        "Tokyo"
    );
    assert_eq!(h.svc.store.settings().favourites, [id]);
    h.until("reconnected", |s| {
        s.status.state == VpnState::Connected && s.status.location.as_deref() == Some("Tokyo")
    });
    assert!(h.sees("Connected to Tokyo"));
    h.shot("connected-tokyo");

    // Settings: LAN access, DNS.
    h.click(Role::Button, "Settings");
    assert_eq!(*h.app.state().nav.top(), Page::Settings);
    h.shot("settings");
    h.click(Role::Switch, "Allow access to devices on the local network");
    assert!(h.svc.store.settings().allow_lan);
    h.click(Role::TextField, "For example 9.9.9.9, 1.1.1.1");
    h.app.type_text("9.9.9.9, nonsense");
    h.click(Role::Button, "Apply");
    assert!(h.sees("Enter IP addresses separated by commas."));
    assert!(h.svc.store.settings().custom_dns.is_empty());
    h.app.state_mut().dns.set_text("9.9.9.9, 2620:fe::fe");
    h.click(Role::Button, "Apply");
    assert_eq!(
        h.svc.store.settings().custom_dns,
        [
            "9.9.9.9".parse::<std::net::IpAddr>().unwrap(),
            "2620:fe::fe".parse().unwrap()
        ]
    );

    // The account, and out.
    h.click(Role::Button, "Account, me@example.com");
    assert!(h.sees("monthly"));
    assert!(h.sees("27 days left"));
    h.shot("account");
    h.click(Role::Button, "Sign out");
    assert!(h.app.state().needs_sign_in());
    assert_eq!(h.svc.store.token(), Ok(None));
    assert_eq!(h.svc.vpn.status().state, VpnState::Disconnected);
    assert!(h.sees("Sign in with your Kyn VPN account."));
}

#[test]
fn a_wireguard_file_instead_of_an_account() {
    let mut h = Harness::new("import");
    h.click(Role::Button, "Use a WireGuard file instead");
    assert!(h.app.state().import_instead);
    h.shot("import");

    // Not a configuration.
    h.app.state_mut().import_text.set_text("hello");
    h.click(Role::Button, "Import");
    assert!(h.app.state().import_error.is_some());
    assert!(h.app.state().needs_sign_in());
    h.shot("import-refused");

    h.app.state_mut().import_text.set_text(WG);
    h.click(Role::Button, "Import");
    assert!(!h.app.state().needs_sign_in());
    assert_eq!(h.svc.store.settings().mode, Mode::Imported);
    assert_eq!(h.svc.store.imported().unwrap().as_deref(), Some(WG));
    assert!(h.sees("Not connected"));
    h.shot("home-imported");

    h.click(Role::Button, "Connect");
    h.until("connected", |s| s.status.state == VpnState::Connected);
    assert!(h.sees("Connected to WireGuard"));

    // Removing it disconnects and leaves nothing to connect with.
    h.click(Role::Button, "Settings");
    h.shot("settings-imported");
    h.click(Role::Button, "Remove");
    assert_eq!(h.svc.vpn.status().state, VpnState::Disconnected);
    assert!(h.app.state().needs_sign_in());
    assert_eq!(h.svc.store.imported(), Ok(None));
}

#[test]
fn a_file_from_the_picker_is_named_after_it() {
    let mut h = Harness::new("file");
    let handle = h.app.handle();
    h.app
        .state_mut()
        .import_file("office.conf", WG.as_bytes(), &handle);
    assert_eq!(
        h.svc.store.settings().imported_name.as_deref(),
        Some("office")
    );
    h.app.state_mut().remove_import(&handle);
    h.app
        .state_mut()
        .import_file("bad.conf", &[0xff, 0xfe], &handle);
    assert_eq!(
        h.app.state().import_error.as_deref(),
        Some("The file couldn't be read.")
    );
}

#[test]
fn a_token_the_server_refuses_signs_out() {
    let mut h = Harness::new("expired");
    h.sign_in();
    // The server forgets the token (signed out elsewhere, expired).
    h.svc
        .store
        .set_token(&kynvpn_core::Token::new("stale"))
        .unwrap();
    let handle = h.app.handle();
    h.app.state_mut().refresh(&handle);
    h.until("signed out", |s| !s.signed_in);
    assert!(h.sees("You've been signed out. Sign in again to connect."));
    assert_eq!(h.svc.store.token(), Ok(None));
}
