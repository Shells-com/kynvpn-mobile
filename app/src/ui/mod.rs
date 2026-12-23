//! The screens.

mod home;
pub mod icons;
mod locations;
mod settings;
mod sign_in;
mod text;

use crate::i18n::t;
use crate::model::{Page, State};
use stipple::prelude::*;

pub fn view(state: &State, cx: &mut Cx<State>) -> Element {
    let screen = if state.needs_sign_in() {
        // No page stack before there is anything to navigate.
        if state.import_instead {
            settings::import(state, cx, true)
        } else {
            sign_in::view(state, cx)
        }
    } else {
        nav_stack(
            cx,
            &state.nav,
            |s| &mut s.nav,
            |cx, page| match *page {
                Page::Home => home::view(state, cx),
                Page::Locations => locations::view(state, cx),
                Page::Settings => settings::view(state, cx),
                Page::Account => settings::account(state, cx),
                Page::SplitTunnel => settings::split_tunnel(state, cx),
                Page::Import => settings::import(state, cx, false),
            },
        )
    };
    toasts(cx, &state.toasts, |s| &mut s.toasts);
    screen
}

/// Smaller, quieter text under or beside something.
fn muted(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    text::flowing(
        text,
        theme.typography.caption,
        theme.palette.text_muted,
        Align::Start,
    )
}

/// Text of the usual size, on as many lines as it takes (Stipple's own
/// `label` is one line, however long).
fn label(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    text::flowing(
        text,
        theme.typography.body,
        theme.palette.text,
        Align::Start,
    )
}

/// A title, centred, on as many lines as it takes.
fn title(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    text::flowing(
        text,
        theme.typography.heading,
        theme.palette.text,
        Align::Center,
    )
}

/// A button that is only its text, in the accent colour, which wraps.
fn text_button(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    let text = text.into();
    Button::from_content(text::flowing(
        text.clone(),
        theme.typography.body,
        theme.palette.primary,
        Align::Center,
    ))
    .variant(Variant::Ghost)
    .view(cx)
    .a11y_label(text)
}

/// Something that went wrong, in the danger colour, announced by screen
/// readers (an alert is named by its label, not by the text it draws).
fn problem(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    let text = text.into();
    text::flowing(
        text.clone(),
        theme.typography.body,
        theme.palette.danger,
        Align::Start,
    )
    .role(Role::Alert)
    .a11y_label(text)
}

/// `main` taking the width that `trailing` (a switch, a chevron, buttons)
/// leaves, the lot centred on one line.
///
/// A grid and not a row: its columns are sized before its rows, so text
/// that wraps here gets the height of its lines. (In a row inside these
/// cards, a title that wrapped was drawn over the line under it.)
fn beside(main: Element, trailing: Vec<Element>, gap: f64) -> Element {
    let mut columns = vec![Track::fr(1.0)];
    columns.extend(trailing.iter().map(|_| Track::Auto));
    let mut cells = vec![main];
    cells.extend(trailing);
    Element::grid(columns, cells)
        .gap(gap)
        .align(Align::Stretch, Align::Center)
}

/// Kyn VPN's privacy policy and terms.
const PRIVACY_URL: &str = "https://www.kynvpn.com/privacy";
const TERMS_URL: &str = "https://www.kynvpn.com/terms";

/// A text button that opens a page in the browser.
fn link(cx: &mut Cx<State>, text: String, url: &'static str) -> Element {
    text_button(cx, text).on_tap(cx, move |_: &mut State| {
        let _ = stipple::platform::open_url(url);
    })
}

/// A section's title in a settings list.
fn section(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = *cx.theme();
    Element::text(text, theme.typography.caption, theme.palette.text_muted)
        .bold()
        .padding(Insets {
            left: theme.spacing.xs,
            top: theme.spacing.md,
            right: 0.0,
            bottom: 0.0,
        })
}

/// A page under the stack: its bar with a back button, and its content in
/// a scrolling column.
fn page(cx: &mut Cx<State>, title: String, content: Vec<Element>) -> Element {
    let theme = *cx.theme();
    let bar = app_bar(cx, title)
        .back_label(t("back"))
        .on_back(|s: &mut State| {
            s.nav.pop();
        })
        .view(cx);
    column(vec![
        bar,
        scroll(cx)
            .child(
                column(content)
                    .gap(theme.spacing.md)
                    .padding(Insets::uniform(theme.spacing.lg)),
            )
            .grow(1.0),
    ])
    .grow(1.0)
}

/// A line that goes somewhere when tapped: a title, an optional value, and
/// a chevron.
fn nav_row(
    cx: &mut Cx<State>,
    title: String,
    value: Option<String>,
    on_tap: impl FnMut(&mut State) + 'static,
) -> Element {
    let theme = *cx.theme();
    let name = match &value {
        Some(v) => format!("{title}, {v}"),
        None => title.clone(),
    };
    let mut text = vec![label(cx, title)];
    if let Some(v) = value {
        text.push(muted(cx, v));
    }
    beside(
        column(text).gap(2.0),
        vec![icons::icon(
            icons::Icon::Chevron,
            theme.palette.text_muted,
            18.0,
        )],
        theme.spacing.md,
    )
    .padding(Insets::symmetric(theme.spacing.md, theme.spacing.md))
    .fill(theme.palette.surface)
    .border(theme.palette.border, 1.0)
    .radius(12.0)
    .on_tap(cx, on_tap)
    .role(Role::Button)
    .a11y_label(name)
}
