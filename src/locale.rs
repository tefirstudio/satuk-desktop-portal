use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

use toml_edit::{Item, Table, Value};

pub const EN_CATALOG: &str = include_str!("../locales/en.toml");
pub const TR_CATALOG: &str = include_str!("../locales/tr.toml");

pub const LOCKED: &str = "reason.locked";
pub const DENIED: &str = "reason.denied";
pub const DUPLICATE: &str = "reason.duplicate";
pub const DIALOG_UNAVAILABLE: &str = "reason.dialog-unavailable";
pub const DIALOG_TIMEOUT: &str = "reason.dialog-timeout";
pub const CAPTURE_FAILED: &str = "reason.capture-failed";
pub const STOPPED: &str = "reason.stopped";
pub const DIALOG_TITLE: &str = "dialog.title";
pub const DIALOG_BODY: &str = "dialog.body";
pub const DIALOG_ALLOW: &str = "dialog.allow";
pub const DIALOG_DENY: &str = "dialog.deny";
pub const DIALOG_COUNTDOWN: &str = "dialog.countdown";
pub const INDICATOR_TEXT: &str = "indicator.text";
pub const INDICATOR_STOP: &str = "indicator.stop";
pub const USAGE: &str = "usage.usage";
pub const DESCRIPTION: &str = "usage.description";
pub const BAD_OPTION: &str = "usage.bad-option";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Language {
    English,
    Turkish,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::English, Language::Turkish];

    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::Turkish => "tr",
        }
    }

    pub fn from_tag(tag: &str) -> Language {
        for part in tag.split(':') {
            let lowered = part.trim().to_ascii_lowercase();
            let base = lowered.split(['.', '@', '_']).next().unwrap_or("");
            if base == "tr" {
                return Language::Turkish;
            }
        }
        Language::English
    }
}

pub fn select_language(lookup: impl Fn(&str) -> Option<String>) -> Language {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Some(value) = lookup(name)
            && !value.trim().is_empty()
        {
            return Language::from_tag(&value);
        }
    }
    Language::English
}

pub fn system_language() -> Language {
    select_language(|name| std::env::var(name).ok())
}

#[derive(Debug)]
pub enum LocaleError {
    Parse(String),
}

impl fmt::Display for LocaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocaleError::Parse(message) => write!(f, "locale catalog parse error: {message}"),
        }
    }
}

impl std::error::Error for LocaleError {}

#[derive(Debug)]
pub struct Catalog {
    entries: HashMap<Language, HashMap<String, String>>,
}

impl Catalog {
    pub fn parse(en: &str, tr: &str) -> Result<Catalog, LocaleError> {
        let mut entries = HashMap::new();
        entries.insert(Language::English, flatten(en)?);
        entries.insert(Language::Turkish, flatten(tr)?);
        Ok(Catalog { entries })
    }

    pub fn embedded() -> &'static Catalog {
        static CATALOG: OnceLock<Catalog> = OnceLock::new();
        CATALOG.get_or_init(|| {
            Catalog::parse(EN_CATALOG, TR_CATALOG).expect("embedded catalogs must parse")
        })
    }

    pub fn get(&self, language: Language, key: &str) -> Option<&str> {
        self.entries.get(&language)?.get(key).map(String::as_str)
    }

    pub fn contains(&self, language: Language, key: &str) -> bool {
        self.get(language, key).is_some()
    }

    pub fn text(&self, language: Language, key: &str) -> String {
        self.get(language, key)
            .or_else(|| self.get(Language::English, key))
            .map_or_else(|| key.to_owned(), str::to_owned)
    }

    pub fn fill(&self, language: Language, key: &str, value: &str) -> String {
        self.text(language, key).replace("{value}", value)
    }
}

fn flatten(source: &str) -> Result<HashMap<String, String>, LocaleError> {
    let document = source
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| LocaleError::Parse(error.to_string()))?;
    let mut out = HashMap::new();
    walk(document.as_table(), String::new(), &mut out);
    Ok(out)
}

fn walk(table: &Table, prefix: String, out: &mut HashMap<String, String>) {
    for (key, item) in table.iter() {
        let full = if prefix.is_empty() {
            key.to_owned()
        } else {
            format!("{prefix}.{key}")
        };
        match item {
            Item::Value(Value::String(text)) => {
                out.insert(full, text.value().to_owned());
            }
            Item::Table(nested) => walk(nested, full, out),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name: &str| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn selection_order_is_lc_all_messages_lang_language() {
        assert_eq!(
            select_language(env(&[
                ("LC_ALL", "tr_TR.UTF-8"),
                ("LC_MESSAGES", "en_US.UTF-8"),
                ("LANG", "en_US.UTF-8"),
                ("LANGUAGE", "en"),
            ])),
            Language::Turkish
        );
        assert_eq!(
            select_language(env(&[
                ("LC_MESSAGES", "tr_TR.UTF-8"),
                ("LANG", "en_US.UTF-8"),
                ("LANGUAGE", "en"),
            ])),
            Language::Turkish
        );
        assert_eq!(
            select_language(env(&[("LANG", "tr_TR.UTF-8"), ("LANGUAGE", "en")])),
            Language::Turkish
        );
        assert_eq!(
            select_language(env(&[("LANGUAGE", "en")])),
            Language::English
        );
    }

    #[test]
    fn empty_or_missing_variables_fall_back_to_english() {
        assert_eq!(select_language(env(&[("LC_ALL", "")])), Language::English);
        assert_eq!(select_language(env(&[])), Language::English);
        assert_eq!(select_language(env(&[("LANG", "C")])), Language::English);
        assert_eq!(
            select_language(env(&[("LANG", "C.UTF-8")])),
            Language::English
        );
    }

    #[test]
    fn language_lists_pick_the_first_known_language() {
        assert_eq!(Language::from_tag("de:tr"), Language::Turkish,);
        assert_eq!(Language::from_tag("de_DE:tr_TR.UTF-8"), Language::Turkish,);
        assert_eq!(Language::from_tag("tr"), Language::Turkish);
        assert_eq!(Language::from_tag("tr_TR.UTF-8"), Language::Turkish);
        assert_eq!(Language::from_tag("en_US.UTF-8"), Language::English);
    }

    #[test]
    fn embedded_catalogs_are_symmetric() {
        let catalog = Catalog::embedded();
        for language in Language::ALL {
            for key in [
                LOCKED,
                DENIED,
                DUPLICATE,
                DIALOG_UNAVAILABLE,
                DIALOG_TIMEOUT,
                CAPTURE_FAILED,
                STOPPED,
                DIALOG_TITLE,
                DIALOG_BODY,
                DIALOG_ALLOW,
                DIALOG_DENY,
                DIALOG_COUNTDOWN,
                INDICATOR_TEXT,
                INDICATOR_STOP,
                USAGE,
                DESCRIPTION,
                BAD_OPTION,
                "matrix.x11-screenshot",
                "matrix.x11-screencast",
                "matrix.wayland-screenshot",
                "matrix.wayland-screencast",
            ] {
                assert!(
                    catalog.contains(language, key),
                    "missing {key} in {}",
                    language.code()
                );
            }
        }
        for key in [
            LOCKED,
            DUPLICATE,
            DIALOG_UNAVAILABLE,
            CAPTURE_FAILED,
            STOPPED,
            "matrix.x11-screenshot",
            "matrix.wayland-screencast",
        ] {
            let en = catalog.get(Language::English, key).expect("en");
            let tr = catalog.get(Language::Turkish, key).expect("tr");
            assert!(!en.is_empty());
            assert!(!tr.is_empty());
            assert_ne!(en, tr);
        }
    }

    #[test]
    fn turkish_strings_use_correct_i_and_dotless_i() {
        let catalog = Catalog::embedded();
        let locked = catalog.text(Language::Turkish, LOCKED);
        assert!(locked.contains('ı'), "{locked}");
        assert!(locked.contains("kilitli"), "{locked}");
        let dialog = catalog.text(Language::Turkish, DIALOG_UNAVAILABLE);
        assert!(dialog.contains("Onay"), "{dialog}");
        assert!(dialog.contains("engellendi"), "{dialog}");
        let duplicate = catalog.text(Language::Turkish, DUPLICATE);
        assert!(duplicate.contains("İstek"), "{duplicate}");
        assert!(duplicate.contains('İ'), "{duplicate}");
    }

    #[test]
    fn text_falls_back_to_english_then_the_key() {
        let catalog = Catalog::parse(EN_CATALOG, "unused = \"tr-only\"\n").expect("parse");
        assert_eq!(
            catalog.text(Language::Turkish, USAGE),
            catalog.text(Language::English, USAGE)
        );
        assert_eq!(
            catalog.text(Language::English, "no.such.key"),
            "no.such.key"
        );
        assert_eq!(catalog.text(Language::Turkish, "unused"), "tr-only");
    }

    #[test]
    fn dialog_and_indicator_strings_match_the_catalog() {
        let catalog = Catalog::embedded();
        assert_eq!(
            catalog.text(Language::English, DIALOG_TITLE),
            "Screen capture permission"
        );
        assert_eq!(
            catalog.text(Language::Turkish, DIALOG_TITLE),
            "Ekran görüntüsü izni"
        );
        assert_eq!(catalog.text(Language::English, DIALOG_ALLOW), "Allow");
        assert_eq!(catalog.text(Language::Turkish, DIALOG_ALLOW), "İzin ver");
        assert_eq!(catalog.text(Language::English, DIALOG_DENY), "Deny");
        assert_eq!(catalog.text(Language::Turkish, DIALOG_DENY), "Reddet");
        assert_eq!(
            catalog.text(Language::English, INDICATOR_TEXT),
            "Screen being captured"
        );
        assert_eq!(
            catalog.text(Language::Turkish, INDICATOR_TEXT),
            "Ekran görüntüsü alınıyor"
        );
        assert_eq!(catalog.text(Language::English, INDICATOR_STOP), "Stop");
        assert_eq!(catalog.text(Language::Turkish, INDICATOR_STOP), "Durdur");
    }

    #[test]
    fn fill_replaces_the_value_placeholder() {
        let catalog = Catalog::embedded();
        let text = catalog.fill(Language::English, BAD_OPTION, "--nope");
        assert!(text.contains("--nope"), "{text}");
    }

    #[test]
    fn flatten_walks_nested_tables() {
        let map = flatten("[a]\nb = \"x\"\n[a.c]\nd = \"y\"\n").expect("parse");
        assert_eq!(map.get("a.b").map(String::as_str), Some("x"));
        assert_eq!(map.get("a.c.d").map(String::as_str), Some("y"));
    }
}
