//! Choosing where to connect.

use super::icons::{Icon, icon};
use super::{beside, label, muted, page, section};
use crate::i18n::{t, tf};
use crate::model::State;
use kynvpn_core::Region;
use stipple::prelude::*;

pub fn view(state: &State, cx: &mut Cx<State>) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let mut rows = Vec::new();

    if state.regions.is_empty() {
        rows.push(if state.loading_regions {
            row(vec![spinner(cx)]).align(Align::Center, Align::Center)
        } else {
            column(vec![
                muted(cx, t("locations.empty")),
                button(cx, t("locations.retry")).on_tap(cx, {
                    let handle = handle.clone();
                    move |s: &mut State| s.refresh(&handle)
                }),
            ])
            .gap(theme.spacing.md)
        });
        return page(cx, t("locations.title"), rows);
    }

    rows.push(choice(
        cx,
        None,
        t("locations.automatic"),
        Some(t("locations.automatic.hint")),
        None,
        state.settings.location.is_none() || state.chosen_region().is_none(),
        true,
    ));

    let is_fav = |r: &Region| state.settings.favourites.contains(&r.id);
    let favourites: Vec<&Region> = state.regions.iter().filter(|r| is_fav(r)).collect();
    if !favourites.is_empty() {
        rows.push(section(cx, t("locations.favourites")));
        for r in favourites {
            rows.push(region_row(state, cx, r));
        }
        rows.push(section(cx, t("locations.all")));
    }
    for r in state.regions.iter().filter(|r| !is_fav(r)) {
        rows.push(region_row(state, cx, r));
    }
    page(cx, t("locations.title"), rows)
}

fn region_row(state: &State, cx: &mut Cx<State>, region: &Region) -> Element {
    let available = !region.offline && !region.servers.is_empty();
    let latency = if !available {
        Some(t("locations.offline"))
    } else {
        match state.latency.get(&region.id) {
            Some(Some(d)) => Some(tf(
                "locations.ms",
                &[("ms", &d.as_millis().max(1).to_string())],
            )),
            // Measured, no answer: nothing to say; it may still connect.
            Some(None) | None => None,
        }
    };
    choice(
        cx,
        Some(region),
        region.name.clone(),
        latency,
        Some(state.settings.favourites.contains(&region.id)),
        state.settings.location.as_deref() == Some(region.id.as_str()),
        available,
    )
}

/// One line of the list: the country, the name, a note, the favourite star
/// and the check mark of the chosen one.
fn choice(
    cx: &mut Cx<State>,
    region: Option<&Region>,
    name: String,
    note: Option<String>,
    favourite: Option<bool>,
    selected: bool,
    available: bool,
) -> Element {
    let theme = *cx.theme();
    let handle = cx.handle();
    let id = region.map(|r| r.id.clone());

    // The country code where a flag would be: flags are emoji sequences,
    // which not every renderer draws as one glyph.
    let mark = match region {
        Some(r) => Element::text(
            r.country.clone(),
            theme.typography.caption,
            theme.palette.text_muted,
        )
        .bold(),
        None => icon(Icon::Power, theme.palette.text_muted, 16.0),
    };
    let badge = Element::layers(vec![
        Element::boxed(BoxStyle::filled(theme.palette.background).radius(6.0)),
        column(vec![mark]).align(Align::Center, Align::Center),
    ])
    .width(36.0)
    .height(26.0);

    let mut text = vec![label(cx, name.clone())];
    if let Some(n) = &note {
        text.push(muted(cx, n.clone()));
    }
    let main = Element::grid(
        vec![Track::Auto, Track::fr(1.0)],
        vec![badge, column(text).gap(2.0)],
    )
    .gap(theme.spacing.md)
    .align(Align::Stretch, Align::Center)
    .padding(Insets::symmetric(theme.spacing.md, theme.spacing.md));
    let main = if available {
        let pick = id.clone();
        main.on_tap(cx, move |s: &mut State| {
            s.choose_location(pick.clone(), &handle)
        })
        .role(Role::Button)
        .a11y_label(match &note {
            Some(n) => format!("{name}, {n}"),
            None => name.clone(),
        })
        .selected(selected)
    } else {
        main.opacity(0.5)
    };

    let mut line = Vec::new();
    if selected {
        line.push(icon(Icon::Check, theme.palette.primary, 20.0));
    }
    if let (Some(fav), Some(id)) = (favourite, id) {
        let (which, color, key) = if fav {
            (
                Icon::Star,
                theme.palette.warning,
                "locations.favourite.remove",
            )
        } else {
            (
                Icon::StarOutline,
                theme.palette.text_muted,
                "locations.favourite.add",
            )
        };
        line.push(
            Button::from_content(icon(which, color, 20.0))
                .variant(Variant::Ghost)
                .view(cx)
                .on_tap(cx, move |s: &mut State| s.toggle_favourite(&id))
                .a11y_label(tf(key, &[("name", &name)])),
        );
    } else {
        // Keep the check marks in one column.
        line.push(Element::boxed(BoxStyle::filled(Color::TRANSPARENT)).width(8.0));
    }
    beside(main, line, 0.0)
        .fill(theme.palette.surface)
        .border(
            if selected {
                theme.palette.primary
            } else {
                theme.palette.border
            },
            1.0,
        )
        .radius(12.0)
}
