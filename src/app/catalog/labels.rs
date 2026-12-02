use super::{resolve, watch};
use crate::app::i18n::Locale;
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Default)]
pub(super) struct Labels {
    translations: BTreeMap<&'static str, BTreeMap<String, String>>,
    order: BTreeMap<String, usize>,
}

impl Labels {
    pub(super) fn load(root: &resolve::Root, watched: &mut watch::Snapshot) -> Self {
        let directory = Path::new(".cache/resources");
        let mut read = |file: &str| {
            let relative = directory.join(file);
            watched.record(&root.join(&relative));
            let path = resolve::file(root, &relative).ok()?;
            resolve::read(&path, 1024 * 1024).ok()
        };
        let order = read("narrator_order.json")
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(rank, name)| (name, rank))
            .collect();
        let mut translations = BTreeMap::new();
        for locale in Locale::ALL {
            let key = locale.key();
            let language = key.split('-').next().unwrap_or(key);
            let Some(bytes) =
                read(&format!("lang_{key}.txt")).or_else(|| read(&format!("lang_{language}.txt")))
            else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let entries = text
                .trim_start_matches('\u{feff}')
                .lines()
                .filter_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    let key = serde_json::from_str::<String>(key.trim()).ok()?;
                    let value = serde_json::from_str::<String>(value.trim()).ok()?;
                    (!value.is_empty()).then_some((key, value))
                });
            translations.insert(key, entries.collect());
        }
        Self {
            translations,
            order,
        }
    }

    pub(super) fn text<'a>(&'a self, locale: Locale, label: &'a str) -> &'a str {
        self.translations
            .get(locale.key())
            .and_then(|entries| entries.get(label))
            .map_or(label, String::as_str)
    }

    pub(super) fn rank(&self, collection: &str) -> usize {
        self.order.get(collection).copied().unwrap_or(usize::MAX)
    }
}
