//! The few icons the app draws, as SVG in the theme's colors. Glyphs like
//! a star or a check mark aren't in every phone's fonts; these always are.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use stipple::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Power,
    Chevron,
    Check,
    Star,
    StarOutline,
    Gear,
    Offline,
}

impl Icon {
    /// The shapes, in a 24 by 24 box. `C` is the colour.
    fn body(self) -> &'static str {
        match self {
            Icon::Power => {
                r#"<g fill="none" stroke="C" stroke-width="2.2" stroke-linecap="round"><path d="M12 3.5v8.5"/><path d="M6.8 6.6a8 8 0 1 0 10.4 0"/></g>"#
            }
            Icon::Chevron => {
                r#"<path d="M9 5l7 7-7 7" fill="none" stroke="C" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#
            }
            Icon::Check => {
                r#"<path d="M4.5 12.5l5 5L19.5 7" fill="none" stroke="C" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/>"#
            }
            Icon::Star => {
                r#"<path d="M12 3l2.7 5.6 6.1.8-4.5 4.3 1.1 6.1L12 16.9 6.6 19.8l1.1-6.1L3.2 9.4l6.1-.8z" fill="C" stroke="C" stroke-width="1.5" stroke-linejoin="round"/>"#
            }
            Icon::StarOutline => {
                r#"<path d="M12 3l2.7 5.6 6.1.8-4.5 4.3 1.1 6.1L12 16.9 6.6 19.8l1.1-6.1L3.2 9.4l6.1-.8z" fill="none" stroke="C" stroke-width="1.5" stroke-linejoin="round"/>"#
            }
            Icon::Gear => {
                r#"<g fill="none" stroke="C" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3.2"/><path d="M12 2.8v2.6M12 18.6v2.6M2.8 12h2.6M18.6 12h2.6M5.5 5.5l1.8 1.8M16.7 16.7l1.8 1.8M5.5 18.5l1.8-1.8M16.7 7.3l1.8-1.8"/></g>"#
            }
            Icon::Offline => {
                r#"<g fill="none" stroke="C" stroke-width="2" stroke-linecap="round"><path d="M4 4l16 16"/><path d="M8.5 15.5a5 5 0 0 1 7 0"/><path d="M5 12a10 10 0 0 1 4-2.6M14 9a10 10 0 0 1 5 3"/><circle cx="12" cy="19" r="0.8" fill="C"/></g>"#
            }
        }
    }
}

fn hex(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// The parsed icons, by shape and colour.
type Cache = Mutex<HashMap<(Icon, [u8; 3]), Arc<Svg>>>;

/// The icon in `color`, `size` logical pixels square.
pub fn icon(which: Icon, color: Color, size: f64) -> Element {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .expect("icon cache");
    let doc = cache
        .entry((which, [color.r, color.g, color.b]))
        .or_insert_with(|| {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">{}</svg>"#,
                which.body().replace('C', &hex(color))
            );
            Arc::new(Svg::parse(text.as_bytes()).expect("the icons are valid SVG"))
        })
        .clone();
    stipple::widgets::svg(&doc).width(size).height(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_parses_and_draws_something() {
        for which in [
            Icon::Power,
            Icon::Chevron,
            Icon::Check,
            Icon::Star,
            Icon::StarOutline,
            Icon::Gear,
            Icon::Offline,
        ] {
            let text = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">{}</svg>"#,
                which.body().replace('C', "#ff0000")
            );
            let doc = Svg::parse(text.as_bytes()).unwrap_or_else(|e| panic!("{which:?}: {e:?}"));
            let pixels = doc.rasterize(PhysicalSize::new(48, 48), ImageFit::Contain);
            let inked = pixels.as_bytes().chunks(4).filter(|p| p[3] > 0).count();
            assert!(inked > 40, "{which:?} drew {inked} pixels");
        }
    }
}
