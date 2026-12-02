#[path = "avatar.rs"]
mod avatar;
use crate::app::document::VoiceRef;
use crate::app::{
    catalog::Catalog,
    editor::EditorApp,
    render::{self, Config},
    transport::Transport,
};
pub(super) use avatar::Avatar;
use eframe::egui;
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

struct LoadedCatalog {
    catalog: Catalog,
    config: Result<Option<Config>, String>,
    avatars: BTreeMap<String, Avatar>,
}

pub(super) struct CatalogLoad {
    roots: Vec<PathBuf>,
    dictionary: Option<PathBuf>,
    result: Receiver<Result<LoadedCatalog, String>>,
}

fn load_avatars(catalog: &Catalog) -> BTreeMap<String, Avatar> {
    catalog
        .voices
        .iter()
        .filter_map(|voice| {
            let bytes: Arc<[u8]> = Arc::from(voice.avatar.as_deref()?);
            let mut content = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut content);
            let uri = format!(
                "bytes://voice-avatar/{}/{:016x}.jpg",
                voice.key,
                content.finish()
            );
            Some((voice.key.clone(), Avatar::new(uri, bytes)))
        })
        .collect()
}

impl EditorApp {
    pub(crate) fn selected_voice(&self) -> Option<&crate::app::catalog::Voice> {
        self.catalog
            .voice(&self.project.blocks.get(self.selected()?)?.narrator)
    }
    pub(crate) fn narrator_color(&self, key: &VoiceRef) -> egui::Color32 {
        self.catalog
            .identity_source(&key.identity)
            .map(|voice| egui::Color32::from_rgb(voice.color[0], voice.color[1], voice.color[2]))
            .unwrap_or(crate::app::style::TEXT)
    }
    pub(crate) fn paint_avatar(&self, ui: &egui::Ui, reference: &VoiceRef, rect: egui::Rect) {
        if let Some(voice) = self.catalog.identity_source(&reference.identity) {
            self.paint_instance_avatar(ui, &voice.key, rect);
        }
    }
    pub(crate) fn paint_instance_avatar(&self, ui: &egui::Ui, key: &str, rect: egui::Rect) {
        let key = self
            .catalog
            .instance(key)
            .and_then(|voice| self.catalog.identity_source(&voice.collection_name))
            .map_or(key, |voice| voice.key.as_str());
        if let Some(avatar) = self.avatar_cache.get(key) {
            avatar.paint(ui, rect);
        }
    }
    pub(crate) fn set_portrait_visible(&mut self, visible: bool) {
        if self.resources.show_portrait != visible {
            self.resources.show_portrait = visible;
            if let Err(error) = self.settings_state.save_now(&self.resources) {
                self.error = Some(error);
            }
        }
    }
    pub(crate) fn default_narrator(&self) -> VoiceRef {
        let preferred = self
            .resources
            .preferred_voice
            .as_deref()
            .unwrap_or("彩澄しゅお");
        self.catalog
            .voices
            .iter()
            .filter(|voice| voice.collection_name == preferred || voice.name == preferred)
            .filter_map(|voice| Some((voice, voice.default_language?)))
            .reduce(|current, voice| {
                if voice.0.version > current.0.version {
                    voice
                } else {
                    current
                }
            })
            .or_else(|| {
                self.catalog
                    .voices
                    .iter()
                    .find_map(|voice| Some((voice, voice.default_language?)))
            })
            .map(|(voice, language)| VoiceRef::latest(&voice.collection_name, language.name()))
            .unwrap_or_default()
    }
    pub(crate) fn append_narrator(&self, requested: Option<&str>) -> VoiceRef {
        requested
            .and_then(|key| self.catalog.instance(key))
            .and_then(|voice| {
                Some(VoiceRef::latest(
                    &voice.collection_name,
                    voice.default_language?.name(),
                ))
            })
            .or_else(|| {
                self.project
                    .blocks
                    .last()
                    .map(|block| block.narrator.clone())
            })
            .unwrap_or_else(|| self.default_narrator())
    }
    pub(crate) fn narrator_name(&self, key: &VoiceRef) -> String {
        if key.is_empty() {
            return self.tr("ボイスを選択", "Select a voice").to_owned();
        }
        self.catalog
            .voice(key)
            .or_else(|| self.catalog.identity_source(&key.identity))
            .map_or(key.identity.as_str(), |voice| {
                voice.label(self.locale, &voice.name)
            })
            .to_owned()
    }
    pub(crate) fn instance_name(&self, key: &str) -> String {
        self.catalog
            .instance(key)
            .map(|voice| voice.label(self.locale, &voice.name).to_owned())
            .unwrap_or_else(|| {
                self.tr("利用できないボイス", "Unavailable voice")
                    .to_owned()
            })
    }
    pub(crate) fn instance_color(&self, key: &str) -> egui::Color32 {
        self.catalog
            .instance(key)
            .and_then(|voice| self.catalog.identity_source(&voice.collection_name))
            .map(|voice| egui::Color32::from_rgb(voice.color[0], voice.color[1], voice.color[2]))
            .unwrap_or(crate::app::style::TEXT)
    }
    pub(super) fn refresh_voice_catalog(&mut self) -> Result<(), String> {
        self.catalog_retried = false;
        self.begin_voice_refresh()
    }

    pub(super) fn recover_voice_catalog(&mut self, error: &str) -> bool {
        let stale = error.starts_with(render::STALE_VOICE)
            || error == "Playback resources changed after query preparation";
        if !stale || self.catalog_retried {
            return false;
        }
        self.catalog_retried = true;
        if let Err(error) = self.begin_voice_refresh() {
            self.transport = Transport::Stopped;
            self.error = Some(error);
        }
        true
    }

    fn begin_voice_refresh(&mut self) -> Result<(), String> {
        self.reload_voices()?;
        let transport = self.transport;
        if transport == Transport::Playing && self.player.loaded() {
            self.playhead = self.player.position();
        }
        let seek = self.pending_control_seek.take();
        self.query_basis_current = false;
        self.invalidate_audio();
        self.pending_control_seek = seek;
        let _ = self.player.take_error();
        self.export.forget_preparation();
        self.transport = transport;
        Ok(())
    }

    pub(crate) fn reload_voices(&mut self) -> Result<(), String> {
        if self.catalog_load.is_some() {
            return Ok(());
        }
        let roots = self.resources.voice_roots.clone();
        let dictionary = self.resources.dictionary.clone();
        let (send, result) = mpsc::sync_channel(1);
        let load_roots = roots.clone();
        let load_dictionary = dictionary.clone();
        thread::Builder::new()
            .name("roicepeak-catalog".into())
            .spawn(move || {
                let loaded = Catalog::load_for_editor(&load_roots).map(|catalog| {
                    let config = if catalog.voices.is_empty() {
                        Ok(None)
                    } else {
                        Config::from_catalog(load_dictionary, &catalog).map(Some)
                    };
                    let avatars = load_avatars(&catalog);
                    LoadedCatalog {
                        catalog,
                        config,
                        avatars,
                    }
                });
                let _ = send.send(loaded);
            })
            .map_err(|error| error.to_string())?;
        self.catalog_load = Some(CatalogLoad {
            roots,
            dictionary,
            result,
        });
        Ok(())
    }

    pub(super) fn poll_voice_catalog(&mut self, ctx: &egui::Context) {
        if self.catalog_load.is_none()
            && self
                .catalog_monitor
                .as_ref()
                .is_some_and(|monitor| monitor.changed())
            && let Err(error) = self.refresh_voice_catalog()
        {
            self.error = Some(error);
        }
        let Some(load) = &self.catalog_load else {
            return;
        };
        let result = match load.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(40));
                return;
            }
            Err(TryRecvError::Disconnected) => Err("Voice catalog worker stopped".into()),
        };
        let current = load.roots == self.resources.voice_roots
            && load.dictionary == self.resources.dictionary;
        self.catalog_load = None;
        if !current {
            if let Err(error) = self.reload_voices() {
                self.transport = Transport::Stopped;
                self.error = Some(error);
            }
            ctx.request_repaint();
            return;
        }
        let (mut catalog, config, mut avatars) = match result {
            Ok(LoadedCatalog {
                catalog,
                config: Ok(config),
                avatars,
            }) => (catalog, config, avatars),
            Ok(LoadedCatalog {
                catalog,
                config: Err(error),
                avatars,
            }) => {
                self.error = Some(error);
                (catalog, None, avatars)
            }
            Err(error) => {
                self.transport = Transport::Stopped;
                self.error = Some(error);
                return;
            }
        };
        let transport = self.transport;
        let seek = self.pending_control_seek.take();
        self.query_basis_current = false;
        self.invalidate_audio();
        self.pending_control_seek = seek;
        self.export.forget_preparation();
        self.portrait_state.clear_resources();
        for (key, old) in std::mem::take(&mut self.avatar_cache) {
            match avatars.get_mut(&key) {
                Some(new) if new.uri == old.uri => *new = old,
                _ => ctx.forget_image(&old.uri),
            }
        }
        self.avatar_cache = avatars;
        self.catalog_monitor = std::mem::take(&mut catalog.watched).monitor(ctx);
        self.catalog = catalog;
        self.render_config = config.map(|mut config| {
            config.value_policy = self.resources.value_policy();
            config
        });
        let default = self.default_narrator();
        for block in &mut self.project.blocks {
            if block.narrator.is_empty() {
                block.narrator = default.clone();
            }
        }
        self.transport = transport;
        if self.transport == Transport::Playing {
            if let Err(error) = self.prepare_playback() {
                self.error.get_or_insert(error);
            }
        } else {
            self.prepare_project();
        }
    }
}
