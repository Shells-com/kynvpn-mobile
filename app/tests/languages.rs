//! The app in each of its languages: the same walk (sign in, connect, the
//! settings), found by what each language calls things.
//!
//! One test, one language at a time: the strings are the process's.
//! Set `KYNVPN_SCREENSHOTS=dir` to keep a PNG of each screen.

mod common;

use common::Harness;
use kynvpn::i18n::{LANGUAGES, t, tf};
use kynvpn::model::Page;
use kynvpn_core::VpnState;
use stipple::prelude::*;

#[test]
fn every_language_signs_in_connects_and_shows_its_settings() {
    for language in LANGUAGES {
        let at = |screen: &str| format!("{language}: {screen}");
        let mut h = Harness::in_language(&format!("lang-{language}"), language);
        assert!(h.sees(&t("signin.intro")), "{}", at("sign-in"));
        h.fits(&at("sign-in"));
        h.shot("sign-in");

        // What the screen says when the form is sent empty.
        h.click(Role::Button, &t("signin.submit"));
        assert!(h.sees(&t("signin.error.empty")), "{}", at("sign-in"));
        h.fits(&at("sign-in, empty"));
        h.sign_in();

        h.click(Role::Button, &t("home.connect"));
        h.until("connected", |s| s.status.state == VpnState::Connected);
        let location = h.app.state().status.location.clone().unwrap_or_default();
        assert!(!location.is_empty(), "{}", at("connected somewhere"));
        assert!(
            h.sees(&tf("status.connected.to", &[("location", &location)])),
            "{}",
            at("the status line")
        );
        h.fits(&at("connected"));
        h.shot("connected");

        h.click(Role::Button, &t("home.settings"));
        assert_eq!(*h.app.state().nav.top(), Page::Settings, "{language}");
        assert!(h.sees(&t("settings.lan")), "{}", at("settings"));
        h.fits(&at("settings"));
        h.shot("settings");

        for page in [
            Page::Account,
            Page::SplitTunnel,
            Page::Import,
            Page::Locations,
        ] {
            let nav = &mut h.app.state_mut().nav;
            nav.pop();
            nav.push(page);
            h.app.run_pending();
            h.fits(&at(&format!("{page:?}")));
            h.shot(&format!("{page:?}").to_lowercase());
        }
    }
}
