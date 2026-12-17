//! The connection screen: the switch, the status, and where to.

use super::icons::{Icon, icon};
use super::{muted, nav_row};
use crate::i18n::{t, tf};
use crate::model::{Page, State, bytes_text, duration_text, error_text, status_title};
use kynvpn_core::store::Mode;
use kynvpn_core::{VpnState, VpnStatus};
use stipple::prelude::*;

const BUTTON: f64 = 156.0;

pub fn view(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let status = &state.status;

    let settings = Button::from_content(icon(Icon::Gear, theme.palette.text, 22.0))
        .variant(Variant::Ghost)
        .view(cx)
        .on_tap(cx, |s: &mut State| s.nav.push(Page::Settings))
        .a11y_label(t("home.settings"));
    let bar = app_bar(cx, t("app.name")).actions(vec![settings]).view(cx);

    let mut body = Vec::new();
    if !stipple::platform::network().online {
        body.push(
            row(vec![
                icon(Icon::Offline, theme.palette.text, 18.0),
                label(cx, t("home.offline")),
            ])
            .gap(theme.spacing.sm)
            .align(Align::Center, Align::Center)
            .padding(Insets::symmetric(theme.spacing.md, theme.spacing.sm))
            .fill(theme.palette.warning)
            .radius(8.0)
            .role(Role::Alert)
            .a11y_label(t("home.offline")),
        );
    }
    body.push(spacer());
    body.push(power_button(cx, status).align_self(Align::Center));
    body.push(
        heading(cx, status_title(status))
            .align_self(Align::Center)
            .wrap(),
    );
    body.push(detail(cx, state).align_self(Align::Center));
    body.push(spacer());

    if let Some(a) = &state.account
        && state.settings.mode == Mode::Account
        && (a.expired || !a.active)
    {
        let url = a.renew_url.clone();
        let mut line = vec![muted(cx, t("home.inactive")).grow(1.0)];
        if url.starts_with("https://") {
            line.push(
                Button::new(t("home.renew"))
                    .variant(Variant::Secondary)
                    .view(cx)
                    .on_tap(cx, move |_: &mut State| {
                        let _ = stipple::platform::open_url(&url);
                    }),
            );
        }
        body.push(
            row(line)
                .gap(theme.spacing.md)
                .align(Align::Start, Align::Center),
        );
    }

    body.push(match state.settings.mode {
        Mode::Account => nav_row(
            cx,
            t("home.location"),
            Some(location_name(state)),
            move |s: &mut State| {
                s.nav.push(Page::Locations);
                s.refresh(&handle);
            },
        ),
        Mode::Imported => nav_row(
            cx,
            t("settings.wireguard"),
            state.settings.imported_name.clone(),
            |s: &mut State| s.nav.push(Page::Settings),
        ),
    });

    column(vec![
        bar,
        column(body)
            .gap(theme.spacing.md)
            .padding(Insets::uniform(theme.spacing.lg))
            .grow(1.0),
    ])
    .grow(1.0)
}

/// The chosen location, or "Automatic" with where that led while connected.
fn location_name(state: &State) -> String {
    match state.chosen_region() {
        Some(r) => r.name.clone(),
        None => match (&state.status.location, state.status.is_active()) {
            (Some(l), true) => format!("{} ({l})", t("home.automatic")),
            _ => t("home.automatic"),
        },
    }
}

/// The round button: green when connected, amber on the way, plain when off.
fn power_button(cx: &mut Cx<State>, status: &VpnStatus) -> Element {
    let theme = *cx.theme();
    let (fill, ink, name) = match status.state {
        VpnState::Connected => (theme.palette.success, Color::WHITE, t("home.disconnect")),
        VpnState::Connecting | VpnState::Reconnecting => {
            (theme.palette.warning, Color::WHITE, t("home.cancel"))
        }
        VpnState::Disconnected | VpnState::Failed => (
            theme.palette.surface,
            theme.palette.text_muted,
            t("home.connect"),
        ),
    };
    Element::layers(vec![
        Element::boxed(
            BoxStyle::filled(fill)
                .radius(BUTTON / 2.0)
                .border(theme.palette.border, 2.0),
        ),
        column(vec![icon(Icon::Power, ink, 64.0)]).align(Align::Center, Align::Center),
    ])
    .width(BUTTON)
    .height(BUTTON)
    .on_tap(cx, State::toggle_vpn)
    .role(Role::Button)
    .a11y_label(name)
    .pressed(|e| e.opacity(0.8))
}

/// Under the status: how long and how much, or what went wrong.
fn detail(cx: &mut Cx<State>, state: &State) -> Element {
    let theme = *cx.theme();
    let status = &state.status;
    if let Some(e) = &status.error
        && status.state != VpnState::Connected
    {
        let color = if status.state == VpnState::Failed {
            theme.palette.danger
        } else {
            theme.palette.text_muted
        };
        let text = error_text(e, status.state);
        return Element::text(text.clone(), theme.typography.body, color)
            .wrap()
            .role(Role::Alert)
            .a11y_label(text);
    }
    if status.state == VpnState::Connected {
        let secs = state.now.saturating_sub(status.since.unwrap_or(state.now));
        return column(vec![
            muted(cx, tf("home.duration", &[("time", &duration_text(secs))]))
                .align_self(Align::Center),
            muted(
                cx,
                tf(
                    "home.traffic",
                    &[
                        ("down", &bytes_text(status.rx_bytes)),
                        ("up", &bytes_text(status.tx_bytes)),
                    ],
                ),
            )
            .align_self(Align::Center),
        ])
        .gap(2.0);
    }
    // Keep the layout still between states.
    muted(cx, " ")
}
