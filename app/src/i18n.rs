//! The app's strings, in the user's language.
//!
//! One catalog for the process, chosen the first time a string is asked
//! for and again when the user's languages change. The VPN service asks too
//! (for its notification), and may run with no UI at all.

use std::sync::{Arc, RwLock};
use stipple::locale::{Catalog, negotiate};
use stipple::platform;

/// The languages there is a catalog for. The first is the fallback.
pub const LANGUAGES: [&str; 3] = ["en", "fr", "ja"];

const EN: &str = include_str!("../i18n/en.txt");
const FR: &str = include_str!("../i18n/fr.txt");
const JA: &str = include_str!("../i18n/ja.txt");

/// The catalog in use, and the language it is in.
static CATALOG: RwLock<Option<Arc<(String, Catalog)>>> = RwLock::new(None);

fn source(language: &str) -> &'static str {
    match language {
        "fr" => FR,
        "ja" => JA,
        _ => EN,
    }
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

    #[test]
    fn every_catalog_parses_and_has_the_english_keys() {
        let english = keys(EN);
        assert!(english.len() > 100);
        for lang in LANGUAGES {
            Catalog::parse(lang, source(lang)).unwrap_or_else(|e| panic!("{lang}: {e:?}"));
            let theirs = keys(source(lang));
            let extra: Vec<_> = theirs.difference(&english).collect();
            assert!(
                extra.is_empty(),
                "{lang} has keys English doesn't: {extra:?}"
            );
            // Plural categories differ by language (Japanese has only
            // "other"); every other key must be translated.
            let missing: Vec<_> = english
                .difference(&theirs)
                .filter(|k| !k.ends_with(".one"))
                .collect();
            assert!(missing.is_empty(), "{lang} lacks {missing:?}");
        }
    }

    #[test]
    fn translations_keep_the_arguments() {
        let en = Catalog::parse("en", EN).unwrap();
        for lang in &LANGUAGES[1..] {
            let c = Catalog::parse(lang, source(lang)).unwrap();
            for key in keys(source(lang)) {
                assert_eq!(
                    placeholders(&c.text(&key)),
                    placeholders(&en.text(&key)),
                    "{lang}: {key}"
                );
            }
        }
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
