//! Signing in to the account.

use super::{PRIVACY_URL, TERMS_URL, label, link, muted, problem, text_button};
use crate::i18n::t;
use crate::model::State;
use stipple::prelude::*;

const FORGOT_URL: &str = "https://www.kynvpn.com/login";
const CREATE_URL: &str = "https://www.kynvpn.com/pricing";

pub fn view(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();

    let username = text_field(cx, &state.username, |s| &mut s.username)
        .placeholder(t("signin.username"))
        .input_kind(InputKind::Email)
        .autocapitalize(Autocapitalize::Off)
        .autocorrect(false)
        .autofill(Autofill::Username)
        .enter_action(EnterAction::Next);
    let password = password_field(cx, &state.password, |s| &mut s.password)
        .placeholder(t("signin.password"))
        .autofill(Autofill::Password)
        .enter_action(EnterAction::Go)
        .on_submit(cx, {
            let handle = handle.clone();
            move |s: &mut State| s.sign_in(&handle)
        });

    let submit = if state.signing_in {
        row(vec![spinner(cx), label(cx, t("signin.working"))])
            .gap(theme.spacing.sm)
            .align(Align::Center, Align::Center)
            .height(44.0)
    } else {
        button(cx, t("signin.submit")).height(44.0).on_tap(cx, {
            let handle = handle.clone();
            move |s: &mut State| s.sign_in(&handle)
        })
    };

    let mut form = vec![
        heading(cx, t("app.name")),
        muted(cx, t("signin.intro")),
        username,
        password,
    ];
    if let Some(error) = &state.sign_in_error {
        form.push(problem(cx, error));
    }
    form.push(submit);
    // One under the other: side by side they don't fit a narrow phone in
    // every language.
    form.push(link(cx, t("signin.forgot"), FORGOT_URL));
    form.push(link(cx, t("signin.create"), CREATE_URL));
    #[cfg(feature = "test-token")]
    if !state.signing_in {
        let handle = handle.clone();
        form.push(
            Button::new("Use the test account")
                .variant(Variant::Secondary)
                .view(cx)
                .on_tap(cx, move |s: &mut State| s.sign_in_with_test_token(&handle)),
        );
    }
    form.push(
        text_button(cx, t("signin.import")).on_tap(cx, |s: &mut State| {
            if s.has_import {
                // One was imported before: go back to using it.
                s.settings.mode = kynvpn_core::Mode::Imported;
                let _ = s.svc.store.save_settings(&s.settings);
            } else {
                s.import_instead = true;
            }
        }),
    );
    // What the app does with what is typed here, said before it is used
    // (the App Store asks that of a VPN app), and where the rest is said.
    form.push(muted(cx, t("signin.data")));
    form.push(link(cx, t("legal.privacy"), PRIVACY_URL));
    form.push(link(cx, t("legal.terms"), TERMS_URL));

    // As wide as a phone, in the middle of anything wider. A width and not
    // a limit: a centred column is otherwise as wide as its content, which
    // differs by language.
    let width = cx.window_size().width.min(460.0 + 2.0 * theme.spacing.xl);
    scroll(cx)
        .child(
            column(form)
                .gap(theme.spacing.md)
                .padding(Insets::uniform(theme.spacing.xl))
                .width(width)
                .align_self(Align::Center),
        )
        .grow(1.0)
}
