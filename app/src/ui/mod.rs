//! The screens.

mod home;
pub mod icons;
mod locations;
mod settings;
mod sign_in;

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
    Element::text(text, theme.typography.caption, theme.palette.text_muted).wrap()
}

/// Something that went wrong, in the danger colour, announced by screen
/// readers (an alert is named by its label, not by the text it draws).
fn problem(cx: &Cx<State>, text: impl Into<String>) -> Element {
    let theme = cx.theme();
    let text = text.into();
    Element::text(text.clone(), theme.typography.body, theme.palette.danger)
        .wrap()
        .role(Role::Alert)
        .a11y_label(text)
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
    row(vec![
        column(text).gap(2.0).grow(1.0),
        icons::icon(icons::Icon::Chevron, theme.palette.text_muted, 18.0),
    ])
    .gap(theme.spacing.md)
    .align(Align::Start, Align::Center)
    .padding(Insets::symmetric(theme.spacing.md, theme.spacing.md))
    .fill(theme.palette.surface)
    .border(theme.palette.border, 1.0)
    .radius(12.0)
    .on_tap(cx, on_tap)
    .role(Role::Button)
    .a11y_label(name)
}
