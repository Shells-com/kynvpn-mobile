//! Signing in to the account.

use super::{muted, problem};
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
    form.push(
        row(vec![
            link(cx, t("signin.forgot"), FORGOT_URL),
            spacer(),
            link(cx, t("signin.create"), CREATE_URL),
        ])
        .gap(theme.spacing.md),
    );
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
        Button::new(t("signin.import"))
            .variant(Variant::Ghost)
            .view(cx)
            .on_tap(cx, |s: &mut State| {
                if s.has_import {
                    // One was imported before: go back to using it.
                    s.settings.mode = kynvpn_core::Mode::Imported;
                    let _ = s.svc.store.save_settings(&s.settings);
                } else {
                    s.import_instead = true;
                }
            }),
    );

    scroll(cx)
        .child(
            column(form)
                .gap(theme.spacing.md)
                .padding(Insets::uniform(theme.spacing.xl))
                .max_width(460.0)
                .align_self(Align::Center),
        )
        .grow(1.0)
}

/// A text button that opens a page in the browser.
fn link(cx: &mut Cx<State>, text: String, url: &'static str) -> Element {
    Button::new(text)
        .variant(Variant::Ghost)
        .view(cx)
        .on_tap(cx, move |_: &mut State| {
            let _ = stipple::platform::open_url(url);
        })
}
