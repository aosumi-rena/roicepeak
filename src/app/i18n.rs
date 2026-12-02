use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Locale {
    #[serde(rename = "en-us")]
    English,
    #[serde(rename = "zh-cn")]
    SimplifiedChinese,
    #[serde(rename = "zh-tw")]
    TraditionalChinese,
    #[default]
    #[serde(rename = "ja-jp")]
    Japanese,
    #[serde(rename = "ko-kr")]
    Korean,
    #[serde(rename = "de-de")]
    German,
    #[serde(rename = "es-la")]
    Spanish,
    #[serde(rename = "fr-fr")]
    French,
    #[serde(rename = "pt-br")]
    Portuguese,
    #[serde(rename = "ru-ru")]
    Russian,
    #[serde(rename = "vi-vn")]
    Vietnamese,
}

impl Locale {
    pub const ALL: [Self; 11] = [
        Self::English,
        Self::SimplifiedChinese,
        Self::TraditionalChinese,
        Self::Japanese,
        Self::Korean,
        Self::German,
        Self::Spanish,
        Self::French,
        Self::Portuguese,
        Self::Russian,
        Self::Vietnamese,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::English => "en-us",
            Self::SimplifiedChinese => "zh-cn",
            Self::TraditionalChinese => "zh-tw",
            Self::Japanese => "ja-jp",
            Self::Korean => "ko-kr",
            Self::German => "de-de",
            Self::Spanish => "es-la",
            Self::French => "fr-fr",
            Self::Portuguese => "pt-br",
            Self::Russian => "ru-ru",
            Self::Vietnamese => "vi-vn",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::SimplifiedChinese => "简体中文",
            Self::TraditionalChinese => "繁體中文",
            Self::Japanese => "日本語",
            Self::Korean => "한국어",
            Self::German => "Deutsch",
            Self::Spanish => "Español",
            Self::French => "Français",
            Self::Portuguese => "Português",
            Self::Russian => "Русский",
            Self::Vietnamese => "Tiếng Việt",
        }
    }
}

#[derive(Deserialize)]
struct Catalog {
    aliases: BTreeMap<String, String>,
    locales: BTreeMap<String, BTreeMap<String, String>>,
}

fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../assets/locales/catalogue.json"))
            .expect("embedded ROICEPEAK locale catalog")
    })
}

pub fn text(locale: Locale, source: &str) -> &str {
    let data = catalog();
    if locale == Locale::Japanese && data.aliases.contains_key(source) {
        return source;
    }
    let key = data.aliases.get(source).map_or(source, String::as_str);
    if locale == Locale::English {
        return key;
    }
    data.locales
        .get(locale.key())
        .and_then(|entries| entries.get(key))
        .map_or(key, String::as_str)
}

pub fn message(locale: Locale, rendered: &str) -> Cow<'_, str> {
    let exact = text(locale, rendered);
    if exact != rendered {
        return Cow::Borrowed(exact);
    }
    let Some(entries) = catalog().locales.get(locale.key()) else {
        return Cow::Borrowed(rendered);
    };
    for source in entries.keys().filter(|source| source.contains("{}")) {
        let parts: Vec<_> = source.split("{}").collect();
        let Some(mut rest) = rendered.strip_prefix(parts[0]) else {
            continue;
        };
        let mut arguments = Vec::new();
        let mut matched = true;
        for (index, part) in parts[1..].iter().enumerate() {
            if part.is_empty() && index + 2 == parts.len() {
                arguments.push(rest);
                rest = "";
            } else if let Some(at) = rest.find(part) {
                arguments.push(&rest[..at]);
                rest = &rest[at + part.len()..];
            } else {
                matched = false;
                break;
            }
        }
        if matched && rest.is_empty() {
            return Cow::Owned(format(locale, source, &arguments));
        }
    }
    Cow::Borrowed(rendered)
}

pub fn tr<'a>(locale: Locale, japanese: &'a str, english: &'a str) -> &'a str {
    if locale == Locale::Japanese && !japanese.is_empty() {
        japanese
    } else {
        text(locale, english)
    }
}

pub fn format(locale: Locale, source: &str, arguments: &[&str]) -> String {
    let mut output = String::new();
    let mut pieces = text(locale, source).split("{}");
    output.push_str(pieces.next().unwrap_or_default());
    for (index, piece) in pieces.enumerate() {
        output.push_str(arguments.get(index).copied().unwrap_or("{}"));
        output.push_str(piece);
    }
    output
}

#[derive(Serialize)]
pub struct Coverage {
    pub locale: &'static str,
    pub name: &'static str,
    pub catalog_keys: usize,
    pub translated_keys: usize,
}

pub fn coverage() -> Vec<Coverage> {
    let data = catalog();
    let keys = &data.locales[Locale::Japanese.key()];
    Locale::ALL
        .into_iter()
        .map(|locale| Coverage {
            locale: locale.key(),
            name: locale.name(),
            catalog_keys: keys.len(),
            translated_keys: if locale == Locale::English {
                keys.len()
            } else {
                data.locales.get(locale.key()).map_or(0, |entries| {
                    keys.keys().filter(|key| entries.contains_key(*key)).count()
                })
            },
        })
        .collect()
}
