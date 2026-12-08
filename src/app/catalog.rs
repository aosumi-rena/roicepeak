mod artwork;
mod identity;
mod inheritance;
mod labels;
mod language_models;
mod metadata;
mod standalone;
mod style_rows;
pub(super) mod watch;
pub use artwork::PortraitSources;
pub use identity::{EmotionControl, EmotionMetadata, IdentityMetadata};
mod resolve;
mod sources;

use crate::app::document::{VoiceRef, VoiceSourceInfo, VoiceVersion, resolve_source};
use crate::app::render::VoiceBinding;
use roicepeak::speech_frontend::Language;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::Arc,
};

#[derive(Clone, Debug)]
pub struct Portrait {
    pub bytes: Arc<[u8]>,
    pub pixel_size: [u32; 2],
    pub content_key: u64,
    pub default_region: Option<[i32; 4]>,
    pub side_panel_region: Option<[i32; 4]>,
}

#[derive(Clone, Debug)]
pub struct Voice {
    pub key: String,
    pub name: String,
    labels: Arc<labels::Labels>,
    pub collection_name: String,
    pub version: u32,
    pub vendor: String,
    pub languages: Vec<String>,
    pub default_language: Option<Language>,
    pub emotions: Vec<EmotionMetadata>,
    pub can_commercial: bool,
    pub color: [u8; 3],
    pub avatar: Option<Vec<u8>>,
    pub portrait_main: Option<Portrait>,
    pub portrait_sources: PortraitSources,
    pub binding: VoiceBinding,
    pub language_models: BTreeMap<String, Arc<VoiceBinding>>,
}

impl Voice {
    pub fn label<'a>(&'a self, locale: crate::app::i18n::Locale, label: &'a str) -> &'a str {
        self.labels.text(locale, label)
    }

    pub fn picker_rank(&self) -> usize {
        self.labels.rank(&self.collection_name)
    }
}

impl VoiceSourceInfo for Voice {
    fn identity(&self) -> &str {
        &self.collection_name
    }
    fn languages(&self) -> &[String] {
        &self.languages
    }
    fn version(&self) -> u32 {
        self.version
    }
}

#[derive(Default, Clone, Debug)]
pub struct Catalog {
    pub voices: Vec<Voice>,
    pub problems: Vec<String>,
    identities: BTreeMap<String, IdentityMetadata>,
    pub(super) watched: watch::Snapshot,
}

#[derive(Default)]
struct Loader {
    catalog: Catalog,
    sources: BTreeSet<PathBuf>,
    identities: BTreeSet<String>,
    metadata_bytes: usize,
    artwork_bytes: usize,
    records: Vec<inheritance::Record>,
}
impl Loader {
    fn voice(&mut self, root: &resolve::Root, path: PathBuf) -> Result<(), String> {
        self.catalog.watched.record(&path);
        let path = match fs::canonicalize(&path) {
            Ok(path) => path,
            Err(error) => {
                self.catalog
                    .problems
                    .push(format!("{}: {error}", path.display()));
                return Ok(());
            }
        };
        if !path.starts_with(&root.directory) {
            self.catalog.problems.push(format!(
                "{} resolves outside its voice resource root",
                path.display()
            ));
            return Ok(());
        }
        if !self.sources.insert(path.clone()) {
            return Ok(());
        }
        if self.sources.len() > 256 {
            return Err("Voice catalog count limit".into());
        }
        let bytes = match resolve::read(&path, 8 * 1024 * 1024) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.catalog
                    .problems
                    .push(format!("{}: {error}", path.display()));
                return Ok(());
            }
        };
        self.metadata_bytes = self
            .metadata_bytes
            .checked_add(bytes.len())
            .ok_or("Voice metadata size overflow")?;
        if self.metadata_bytes > 64 * 1024 * 1024 {
            return Err("Voice catalog metadata limit".into());
        }
        match inheritance::Record::new(root.directory.clone(), path.clone(), bytes) {
            Ok(record) => self.records.push(record),
            Err(error) => self
                .catalog
                .problems
                .push(format!("{}: {error}", path.display())),
        }
        Ok(())
    }

    fn resolve(&mut self, inspect_portraits: bool) {
        let resolver = inheritance::Resolver::new(&self.records);
        let mut labels = BTreeMap::new();
        for (index, record) in self.records.iter().enumerate() {
            let root = resolve::Root::plain(record.root.clone());
            let strings = labels.entry(&record.root).or_insert_with(|| {
                Arc::new(labels::Labels::load(&root, &mut self.catalog.watched))
            });
            let path = &record.source;
            let voice = resolver.resolve(index).and_then(|resolved| {
                metadata::load(
                    &root,
                    path,
                    Arc::clone(&record.bytes),
                    Arc::clone(strings),
                    resolved,
                    inspect_portraits,
                )
            });
            match voice {
                Ok(mut voice) => {
                    if self.catalog.voices.iter().any(|previous| {
                        previous.key == voice.key
                            && previous.collection_name != voice.collection_name
                    }) {
                        use sha2::{Digest, Sha256};
                        let mut hash = Sha256::new();
                        for field in [&voice.key, &voice.collection_name] {
                            hash.update((field.len() as u32).to_le_bytes());
                            hash.update(field.as_bytes());
                        }
                        hash.update(voice.version.to_le_bytes());
                        voice.key = crate::app::hex::encode(&hash.finalize());
                    }
                    if self.identities.insert(voice.key.clone()) {
                        let artwork = voice.avatar.as_ref().map_or(0, Vec::len)
                            + voice
                                .portrait_main
                                .as_ref()
                                .map_or(0, |portrait| portrait.bytes.len());
                        if self.artwork_bytes.saturating_add(artwork) > 64 * 1024 * 1024 {
                            voice.avatar = None;
                            voice.portrait_main = None;
                            self.catalog.problems.push(format!(
                                "{}: optional artwork exceeds the catalog's 64 MiB artwork budget",
                                path.display()
                            ));
                        } else {
                            self.artwork_bytes += artwork;
                        }
                        self.catalog.voices.push(voice);
                    } else {
                        self.catalog.problems.push(format!("{}: narrator identity {:?} is already supplied by an earlier configured source; keeping that source", path.display(), voice.key));
                    }
                }
                Err(error) => self
                    .catalog
                    .problems
                    .push(format!("{}: {error}", path.display())),
            }
            self.catalog.problems.extend(
                root.take_problems()
                    .into_iter()
                    .map(|problem| format!("{}: {problem}", path.display())),
            );
        }
    }

    fn plain(&mut self, root: PathBuf, voice: Option<PathBuf>) -> Result<(), String> {
        let directory = root.join("voices");
        if voice.is_none() {
            self.catalog.watched.record(&directory);
        }
        let mut entries = voice.into_iter().collect::<Vec<_>>();
        if entries.is_empty() {
            for entry in
                fs::read_dir(&directory).map_err(|e| format!("{}: {e}", directory.display()))?
            {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                {
                    entries.push(entry.path());
                    if entries.len() > 256 {
                        return Err("Voice catalog count limit".into());
                    }
                }
            }
        }
        if entries.is_empty() {
            self.catalog.problems.push(format!(
                "{} contains no voice descriptions",
                directory.display()
            ));
        }
        let root = resolve::Root::plain(root);
        for path in entries {
            self.voice(&root, path)?;
        }
        Ok(())
    }
}

impl Catalog {
    pub fn load_roots(roots: &[PathBuf]) -> Result<Self, String> {
        Self::load(roots, true)
    }

    pub(super) fn load_for_editor(roots: &[PathBuf]) -> Result<Self, String> {
        Self::load(roots, false)
    }

    fn load(roots: &[PathBuf], inspect_portraits: bool) -> Result<Self, String> {
        let mut loader = Loader::default();
        loader.catalog.watched = watch::Snapshot::new(!inspect_portraits);
        for root in roots {
            loader.catalog.watched.record(root);
        }
        let discovered = sources::discover(roots)?;
        loader.catalog.problems = discovered.problems;
        for source in discovered.candidates {
            loader.plain(source.root, source.voice)?;
        }
        loader.resolve(inspect_portraits);
        if !inspect_portraits {
            for voice in &loader.catalog.voices {
                for (path, _) in &voice.binding.metadata_files {
                    loader.catalog.watched.record(path);
                }
                for binding in std::iter::once(&voice.binding)
                    .chain(voice.language_models.values().map(Arc::as_ref))
                {
                    loader.catalog.watched.record(&binding.source);
                    for path in binding.resources.file_paths() {
                        loader.catalog.watched.record(&path);
                    }
                }
                for path in voice.portrait_sources.artwork_files() {
                    loader.catalog.watched.record(path);
                }
            }
        }
        if !roots.is_empty() && loader.catalog.voices.is_empty() {
            loader
                .catalog
                .problems
                .push("Configured search paths contain no usable plain voice descriptions".into());
        }
        loader.catalog.rebuild_identities();
        Ok(loader.catalog)
    }

    pub fn instance(&self, key: &str) -> Option<&Voice> {
        self.voices.iter().find(|voice| voice.key == key)
    }

    pub fn voice(&self, reference: &VoiceRef) -> Option<&Voice> {
        resolve_source(reference, &self.voices)
    }

    pub fn versions(&self, reference: &VoiceRef) -> Vec<u32> {
        let mut versions: Vec<_> = self
            .voices
            .iter()
            .filter(|voice| voice.collection_name == reference.identity)
            .map(|voice| voice.version)
            .collect();
        versions.sort_unstable_by(|a, b| b.cmp(a));
        versions.dedup();
        versions
    }

    pub(crate) fn languages(
        &self,
        reference: &VoiceRef,
    ) -> Vec<roicepeak::speech_frontend::Language> {
        let mut candidate = reference.clone();
        let mut choices: Vec<_> = Language::ALL
            .into_iter()
            .filter(|language| {
                candidate.language = language.name().to_owned();
                self.voice(&candidate).is_some()
            })
            .collect();
        let default = self.default_language(reference);
        choices.sort_by_key(|language| Some(*language) != default);
        choices
    }

    fn default_language(&self, reference: &VoiceRef) -> Option<Language> {
        self.voices
            .iter()
            .filter(|voice| {
                voice.collection_name == reference.identity
                    && match reference.version {
                        VoiceVersion::Latest => true,
                        VoiceVersion::Exact(version) => voice.version == version,
                    }
            })
            .filter_map(|voice| Some((voice.version, voice.default_language?)))
            .reduce(|current, next| if next.0 > current.0 { next } else { current })
            .map(|(_, language)| language)
    }

    pub(crate) fn select_available_language(&self, reference: &mut VoiceRef) {
        if self.voice(reference).is_none()
            && let Some(language) = self.languages(reference).first()
        {
            reference.language = language.name().to_owned();
        }
    }
}
