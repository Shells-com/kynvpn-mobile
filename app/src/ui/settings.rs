//! Settings, the account, split tunnelling and importing a WireGuard file.

use super::{PRIVACY_URL, TERMS_URL, beside, label, muted, nav_row, page, problem, section};
use crate::i18n::{t, tf, tn};
use crate::model::{Page, State};
use kynvpn_core::store::Mode;
use stipple::platform::dialog::{FileDialog, open_file_contents};
use stipple::prelude::*;

const MANAGE_URL: &str = "https://www.kynvpn.com/account";

/// A switch with an explanation under it.
fn toggle(
    cx: &mut Cx<State>,
    title: String,
    hint: Option<String>,
    on: bool,
    on_toggle: impl FnMut(&mut State) + 'static,
) -> Element {
    let theme = *cx.theme();
    // The title on as many lines as it takes, the switch at the end.
    let mut lines = vec![beside(
        label(cx, title.clone()),
        vec![
            Toggle::switch(title, on)
                .label_visible(false)
                .view(cx)
                .on_tap(cx, on_toggle),
        ],
        theme.spacing.md,
    )];
    if let Some(h) = hint {
        lines.push(muted(cx, h));
    }
    card(&theme, lines)
}

/// A bordered group of lines.
fn card(theme: &Theme, lines: Vec<Element>) -> Element {
    column(lines)
        .gap(theme.spacing.sm)
        .padding(Insets::uniform(theme.spacing.md))
        .fill(theme.palette.surface)
        .border(theme.palette.border, 1.0)
        .radius(12.0)
}

pub fn view(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let mut rows = Vec::new();

    // ---- Account ----
    rows.push(section(cx, t("settings.account")));
    if state.signed_in {
        let name = state
            .account
            .as_ref()
            .map(|a| a.username.clone())
            .filter(|n| !n.is_empty());
        rows.push(nav_row(cx, t("settings.account"), name, |s: &mut State| {
            s.nav.push(Page::Account)
        }));
    } else {
        rows.push(
            Button::new(t("settings.account.signin"))
                .variant(Variant::Secondary)
                .view(cx)
                .on_tap(cx, {
                    let handle = handle.clone();
                    move |s: &mut State| s.set_mode(Mode::Account, &handle)
                }),
        );
    }
    if state.signed_in && state.has_import {
        let selected = match state.settings.mode {
            Mode::Account => 0,
            Mode::Imported => 1,
        };
        let pick = handle.clone();
        rows.push(card(
            &theme,
            vec![
                muted(cx, t("settings.mode")),
                choice_chips(
                    cx,
                    [t("settings.mode.account"), t("settings.mode.imported")],
                    selected,
                    move |s: &mut State, i| {
                        let mode = if i == 0 {
                            Mode::Account
                        } else {
                            Mode::Imported
                        };
                        s.set_mode(mode, &pick)
                    },
                ),
            ],
        ));
    }

    // ---- Connection ----
    rows.push(section(cx, t("settings.connection")));
    rows.push(toggle(
        cx,
        t("settings.lan"),
        Some(t("settings.lan.hint")),
        state.settings.allow_lan,
        {
            let handle = handle.clone();
            move |s: &mut State| s.toggle_lan(&handle)
        },
    ));

    let apply = handle.clone();
    let submit = handle.clone();
    let mut dns = vec![
        label(cx, t("settings.dns")),
        row(vec![
            text_field(cx, &state.dns, |s| &mut s.dns)
                .placeholder(t("settings.dns.placeholder"))
                .input_kind(InputKind::Url)
                .autocapitalize(Autocapitalize::Off)
                .autocorrect(false)
                .on_submit(cx, move |s: &mut State| s.apply_dns(&submit))
                .grow(1.0),
            Button::new(t("settings.dns.apply"))
                .variant(Variant::Secondary)
                .view(cx)
                .on_tap(cx, move |s: &mut State| s.apply_dns(&apply)),
        ])
        .gap(theme.spacing.sm),
    ];
    dns.push(if state.dns_error {
        problem(cx, t("settings.dns.error"))
    } else {
        muted(cx, t("settings.dns.hint"))
    });
    rows.push(card(&theme, dns));

    // The kill switch is the system's on Android, ours to set on iOS.
    if cfg!(target_os = "ios") {
        rows.push(toggle(
            cx,
            t("settings.killswitch"),
            Some(t("settings.killswitch.ios")),
            state.settings.kill_switch,
            State::toggle_kill_switch,
        ));
        rows.push(toggle(
            cx,
            t("settings.ondemand"),
            Some(t("settings.ondemand.hint")),
            state.settings.on_demand,
            State::toggle_on_demand,
        ));
    } else {
        rows.push(card(
            &theme,
            vec![
                label(cx, t("settings.killswitch")),
                muted(cx, t("settings.killswitch.android")),
                Button::new(t("settings.killswitch.open"))
                    .variant(Variant::Secondary)
                    .view(cx)
                    .on_tap(cx, |s: &mut State| {
                        s.svc.vpn.open_system_settings();
                    }),
            ],
        ));
        let count = state.settings.excluded_apps.len();
        let value = if count == 0 {
            t("settings.split.none")
        } else {
            tn("settings.split.count", count as u64)
        };
        rows.push(nav_row(cx, t("settings.split"), Some(value), {
            let handle = handle.clone();
            move |s: &mut State| s.open_split_tunnel(&handle)
        }));
    }

    // ---- WireGuard file ----
    rows.push(section(cx, t("settings.wireguard")));
    let mut wg = vec![muted(cx, t("settings.wireguard.hint"))];
    if state.has_import {
        let name = state
            .settings
            .imported_name
            .clone()
            .unwrap_or_else(|| t("import.name"));
        let remove = handle.clone();
        wg.push(
            row(vec![
                label(cx, tf("settings.wireguard.current", &[("name", &name)])).grow(1.0),
                Button::new(t("settings.wireguard.remove"))
                    .variant(Variant::Danger)
                    .view(cx)
                    .on_tap(cx, move |s: &mut State| s.remove_import(&remove)),
            ])
            .gap(theme.spacing.sm)
            .align(Align::Start, Align::Center),
        );
    }
    wg.push(
        Button::new(t("settings.wireguard.import"))
            .variant(Variant::Secondary)
            .view(cx)
            .on_tap(cx, |s: &mut State| {
                s.import_error = None;
                s.nav.push(Page::Import)
            }),
    );
    rows.push(card(&theme, wg));

    // ---- About ----
    rows.push(section(cx, t("settings.about")));
    for (key, url) in [("legal.privacy", PRIVACY_URL), ("legal.terms", TERMS_URL)] {
        rows.push(nav_row(cx, t(key), None, move |_: &mut State| {
            let _ = stipple::platform::open_url(url);
        }));
    }
    rows.push(muted(
        cx,
        tf(
            "settings.version",
            &[("version", env!("CARGO_PKG_VERSION"))],
        ),
    ));

    page(cx, t("settings.title"), rows)
}

pub fn account(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let unknown = || t("account.unknown");
    let a = state.account.clone().unwrap_or_default();
    let field = |cx: &Cx<State>, name: String, value: String| {
        column(vec![muted(cx, name), label(cx, value).selectable()]).gap(2.0)
    };
    let remaining = if a.expired {
        t("account.expired")
    } else if a.days_remaining > 0 && a.days_remaining < 3650 {
        tn("account.days", a.days_remaining as u64)
    } else {
        unknown()
    };
    let details = card(
        &theme,
        vec![
            field(
                cx,
                t("signin.username"),
                Some(a.username.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(unknown),
            ),
            divider(cx),
            field(
                cx,
                t("account.plan"),
                Some(a.plan.clone())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(unknown),
            ),
            divider(cx),
            field(cx, t("account.expires"), remaining),
        ],
    );
    let rows = vec![
        details,
        Button::new(t("account.manage"))
            .variant(Variant::Secondary)
            .view(cx)
            .on_tap(cx, |_: &mut State| {
                let _ = stipple::platform::open_url(MANAGE_URL);
            }),
        Button::new(t("account.signout"))
            .variant(Variant::Danger)
            .view(cx)
            .on_tap(cx, State::sign_out),
    ];
    page(cx, t("account.title"), rows)
}

pub fn split_tunnel(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let mut rows = vec![muted(cx, t("split.hint"))];
    match &state.apps {
        None => rows.push(
            row(vec![spinner(cx), label(cx, t("split.loading"))])
                .gap(8.0)
                .align(Align::Start, Align::Center),
        ),
        Some(apps) if apps.is_empty() => rows.push(muted(cx, t("split.empty"))),
        Some(apps) => {
            let mut lines = Vec::new();
            for app in apps {
                let package = app.package.clone();
                let handle = handle.clone();
                lines.push(checkbox(
                    cx,
                    app.label.clone(),
                    state.settings.excluded_apps.contains(&app.package),
                    move |s: &mut State| s.toggle_excluded(&package, &handle),
                ));
            }
            rows.push(card(&theme, lines));
        }
    }
    page(cx, t("split.title"), rows)
}

/// Importing a configuration: from a file, or pasted. `root` when it stands
/// in for the sign-in screen, with nothing to go back to but that.
pub fn import(state: &State, cx: &mut Cx<State>, root: bool) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let pick = handle.clone();
    let paste = handle.clone();

    let mut rows = vec![
        Button::new(t("import.file"))
            .variant(Variant::Secondary)
            .view(cx)
            .on_tap(cx, move |_: &mut State| {
                let handle = pick.clone();
                open_file_contents(&FileDialog::new().title(t("import.title")), move |file| {
                    // Cancelled: nothing to say.
                    let Some(file) = file else { return };
                    let again = handle.clone();
                    handle.update(move |s| s.import_file(&file.name, &file.bytes, &again));
                });
            }),
        muted(cx, t("import.hint")),
        text_area(cx, &state.import_text, |s| &mut s.import_text)
            .placeholder(t("import.placeholder"))
            .autocapitalize(Autocapitalize::Off)
            .autocorrect(false)
            .height(180.0),
    ];
    if let Some(e) = &state.import_error {
        rows.push(problem(cx, e));
    }
    rows.push(
        button(cx, t("import.submit"))
            .on_tap(cx, move |s: &mut State| s.import_pasted(&paste))
            .disabled(state.import_text.is_empty()),
    );

    if !root {
        return page(cx, t("import.title"), rows);
    }
    let bar = app_bar(cx, t("import.title"))
        .back_label(t("back"))
        .on_back(|s: &mut State| s.import_instead = false)
        .view(cx);
    column(vec![
        bar,
        scroll(cx)
            .child(
                column(rows)
                    .gap(theme.spacing.md)
                    .padding(Insets::uniform(theme.spacing.lg)),
            )
            .grow(1.0),
    ])
    .grow(1.0)
}
