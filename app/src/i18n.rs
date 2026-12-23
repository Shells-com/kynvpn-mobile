//! The app's strings, in the user's language.
//!
//! One catalog for the process, chosen the first time a string is asked
//! for and again when the user's languages change. The VPN service asks too
//! (for its notification), and may run with no UI at all.

use std::sync::{Arc, RwLock};
use stipple::locale::{Catalog, negotiate};
use stipple::platform;

/// The catalogs: the desktop client's languages. The first is the fallback.
const CATALOGS: [(&str, &str); 17] = [
    ("en", include_str!("../i18n/en.txt")),
    ("ar", include_str!("../i18n/ar.txt")),
    ("da", include_str!("../i18n/da.txt")),
    ("de", include_str!("../i18n/de.txt")),
    ("es", include_str!("../i18n/es.txt")),
    ("fr", include_str!("../i18n/fr.txt")),
    ("it", include_str!("../i18n/it.txt")),
    ("ja", include_str!("../i18n/ja.txt")),
    ("ko", include_str!("../i18n/ko.txt")),
    ("nb", include_str!("../i18n/nb.txt")),
    ("nl", include_str!("../i18n/nl.txt")),
    ("pl", include_str!("../i18n/pl.txt")),
    ("pt", include_str!("../i18n/pt.txt")),
    ("ru", include_str!("../i18n/ru.txt")),
    ("tr", include_str!("../i18n/tr.txt")),
    ("zh-Hans", include_str!("../i18n/zh-Hans.txt")),
    ("zh-Hant", include_str!("../i18n/zh-Hant.txt")),
];

/// Translated, and waiting for Stipple to draw it: with Android's Thai
/// font the vowels and tone marks land beside their letters (stipple#110).
/// Checked with the others by the tests, so it is ready when that is fixed.
#[cfg(test)]
const WAITING: [(&str, &str); 1] = [("th", include_str!("../i18n/th.txt"))];

/// The languages there is a catalog for. The first is the fallback.
pub const LANGUAGES: [&str; CATALOGS.len()] = {
    let mut tags = [""; CATALOGS.len()];
    let mut i = 0;
    while i < tags.len() {
        tags[i] = CATALOGS[i].0;
        i += 1;
    }
    tags
};

const EN: &str = CATALOGS[0].1;

/// The catalog in use, and the language it is in.
static CATALOG: RwLock<Option<Arc<(String, Catalog)>>> = RwLock::new(None);

fn source(language: &str) -> &'static str {
    CATALOGS
        .iter()
        .find(|(tag, _)| *tag == language)
        .map_or(EN, |(_, text)| text)
}

/// The catalog for `language`, falling back to English key by key.
pub fn catalog_for(language: &str) -> Catalog {
    let english = Catalog::parse("en", EN).expect("the English catalog parses");
    if language == "en" || !LANGUAGES.contains(&language) {
        return english;
    }
    match Catalog::parse(language, source(language)) {
        Ok(c) => c.fallback(english),
        Err(_) => english,
    }
}

/// Use the best of `preferred` (BCP 47 tags, best first) there is a
/// catalog for.
///
/// The Android service calls this with what Java says: started without an
/// activity, the process has no other way to know the user's languages.
pub fn set_languages<T: AsRef<str>>(preferred: &[T]) {
    let language = negotiate(preferred, &LANGUAGES).unwrap_or(LANGUAGES[0]);
    let mut slot = CATALOG.write().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|c| c.0 == language) {
        return;
    }
    let mut catalog = catalog_for(language);
    catalog.set_locale(platform::locale());
    *slot = Some(Arc::new((language.to_string(), catalog)));
}

/// Choose the catalog again from the system's languages: they changed.
pub fn refresh() {
    set_languages(&platform::preferred_languages());
}

fn catalog() -> Arc<(String, Catalog)> {
    if let Some(c) = CATALOG.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return c.clone();
    }
    refresh();
    let slot = CATALOG.read().unwrap_or_else(|e| e.into_inner());
    slot.as_ref().expect("refresh sets a catalog").clone()
}

/// Whether the language in use reads right to left.
pub fn is_rtl() -> bool {
    stipple::prelude::LayoutDirection::for_language(&catalog().0).is_rtl()
}

/// The string for `key`.
pub fn t(key: &str) -> String {
    catalog().1.text(key)
}

/// The string for `key` with its `{name}` arguments filled in.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    catalog().1.format(key, args)
}

/// The plural form of `key` for `n` (`key.one`, `key.other`, …).
pub fn tn(key: &str, n: u64) -> String {
    catalog().1.plural(key, n as f64, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every catalog in the repository, offered or not.
    fn all() -> Vec<(&'static str, &'static str)> {
        CATALOGS.iter().chain(WAITING.iter()).copied().collect()
    }

    fn keys(text: &str) -> BTreeSet<String> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| l.split('=').next().unwrap().trim().to_string())
            .collect()
    }

    /// `{name}` placeholders in a template.
    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let Some(len) = rest[start..].find('}') else {
                break;
            };
            out.insert(rest[start + 1..start + len].to_string());
            rest = &rest[start + len + 1..];
        }
        out
    }

    /// A plural key without its category (`account.days.one` is
    /// `account.days`), or the key itself.
    fn stem(key: &str) -> &str {
        const CATEGORIES: [&str; 6] = [".zero", ".one", ".two", ".few", ".many", ".other"];
        CATEGORIES
            .iter()
            .find_map(|c| key.strip_suffix(c))
            .unwrap_or(key)
    }

    #[test]
    fn every_catalog_parses_and_has_the_english_keys() {
        let english = keys(EN);
        assert!(english.len() > 100);
        let stems = |keys: &BTreeSet<String>| -> BTreeSet<String> {
            keys.iter().map(|k| stem(k).to_string()).collect()
        };
        assert_eq!(all().len(), 18, "the desktop client's languages");
        for (lang, text) in all() {
            Catalog::parse(lang, text).unwrap_or_else(|e| panic!("{lang}: {e:?}"));
            let theirs = keys(text);
            // Plural categories differ by language (Japanese has only
            // "other", Arabic all six); apart from those the keys are the
            // same, and each plural has the "other" every language has.
            assert_eq!(stems(&theirs), stems(&english), "{lang}");
            for key in english.iter().filter(|k| k.ends_with(".other")) {
                assert!(theirs.contains(key), "{lang} lacks {key}");
            }
        }
    }

    /// Each language's plural forms are the ones its rules ask for: a
    /// category with no text would show the "other" form where it is wrong.
    #[test]
    fn plurals_have_their_languages_categories() {
        for (lang, text) in all() {
            let locale = stipple::locale::Locale::new(lang);
            let have = keys(text);
            for n in (0..=30).chain([100, 101, 102, 111, 1000]) {
                let category = locale.plural(n as f64).name();
                for plural in ["account.days", "settings.split.count"] {
                    assert!(
                        have.contains(&format!("{plural}.{category}")),
                        "{lang}: {plural}.{category} (for {n})"
                    );
                }
            }
        }
    }

    #[test]
    fn translations_keep_the_arguments() {
        let en = Catalog::parse("en", EN).unwrap();
        for (lang, text) in &all()[1..] {
            let c = Catalog::parse(lang, text).unwrap();
            for key in keys(text) {
                // English has no "few" or "many": every form of a plural
                // takes what its "other" does.
                let english = if en.contains(&key) {
                    key.clone()
                } else {
                    format!("{}.other", stem(&key))
                };
                assert_eq!(
                    placeholders(&c.text(&key)),
                    placeholders(&en.text(&english)),
                    "{lang}: {key}"
                );
            }
        }
    }

    /// Stipple draws the full-width marks that sit in the middle of their
    /// square out of place (stipple#108), and nothing in the app makes up
    /// for it: the catalogs use the narrow ones.
    #[test]
    fn no_full_width_marks_stipple_misplaces() {
        for (lang, text) in all() {
            for mark in ['：', '；', '！', '？'] {
                assert!(!text.contains(mark), "{lang} has {mark}");
            }
        }
    }

    /// Android's per-app language setting offers the languages the app
    /// has, and the packaging lists the same ones.
    #[test]
    fn android_and_the_package_list_the_same_languages() {
        let ours: BTreeSet<&str> = LANGUAGES.into_iter().collect();
        let named = |text: &'static str, before: &str| -> BTreeSet<&'static str> {
            text.split(before)
                .skip(1)
                .filter_map(|rest| rest.split('"').next())
                .collect()
        };
        let android = named(
            include_str!("../android/res/xml/locales_config.xml"),
            "<locale android:name=\"",
        );
        assert_eq!(android, ours, "android/res/xml/locales_config.xml");
        let manifest = include_str!("../Cargo.toml");
        let line = manifest
            .lines()
            .find(|l| l.starts_with("languages = ["))
            .expect("languages in Cargo.toml");
        let packaged: BTreeSet<&str> = line.split('"').skip(1).step_by(2).collect();
        assert_eq!(packaged, ours, "languages in Cargo.toml");
    }

    #[test]
    fn formats_and_plurals() {
        let en = catalog_for("en");
        assert_eq!(
            en.format("status.connected.to", &[("location", "Tokyo")]),
            "Connected to Tokyo"
        );
        assert_eq!(en.plural("account.days", 1.0, &[]), "1 day left");
        assert_eq!(en.plural("account.days", 30.0, &[]), "30 days left");
        let ja = catalog_for("ja");
        assert_eq!(ja.plural("account.days", 1.0, &[]), "残り 1 日");
        assert_eq!(catalog_for("fr").text("home.connect"), "Activer");
        // An unknown language is English.
        assert_eq!(catalog_for("xx").text("home.connect"), "Connect");
    }
}
