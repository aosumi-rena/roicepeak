use crate::app::{editor::EditorApp, settings::Preferences};
use eframe::egui;

impl EditorApp {
    pub(crate) fn restore_settings(&mut self) {
        let preferences = &self.resources.editor;
        self.font_points = preferences.font_points;
        self.output_id = preferences.output_id.clone();
        self.global_volume = preferences.global_volume;
        self.loop_playback = preferences.loop_playback;
        self.mode = preferences.mode;
        self.settings_state.loaded(&self.resources);
    }

    fn capture_settings(&mut self, ctx: Option<&egui::Context>, visible: bool) {
        let mut window = self.resources.editor.window.clone();
        if let Some(ctx) = ctx {
            self.settings_state
                .observe_window(&mut window, ctx, visible);
        }
        self.resources.editor = Preferences {
            font_points: self.font_points,
            output_id: self.output_id.clone(),
            global_volume: self.global_volume,
            loop_playback: self.loop_playback,
            mode: self.mode,
            window,
        };
    }

    pub(crate) fn synchronize_settings(&mut self, ctx: &egui::Context, visible: bool) {
        self.capture_settings(Some(ctx), visible);
        let closing = ctx.input(|input| input.viewport().close_requested());
        if closing && (self.quit_approved || (!self.dirty && self.native_save.is_none())) {
            self.closing_settings = Some(self.exit_locations());
            self.poll_close_settings(ctx);
        } else if let Err(error) = self.settings_state.synchronize(&self.resources, ctx) {
            self.error = Some(error);
        }
    }

    pub(crate) fn poll_close_settings(&mut self, ctx: &egui::Context) {
        let Some(locations) = &self.closing_settings else {
            return;
        };
        let closing = ctx.input(|input| input.viewport().close_requested());
        match self.settings_state.poll_close(locations, ctx) {
            Ok(true) => {
                if !closing {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx.request_repaint();
                }
            }
            Ok(false) => {
                if closing {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(40));
            }
            Err(error) => {
                self.closing_settings = None;
                self.quit_approved = false;
                self.error = Some(error);
                if closing {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                ctx.request_repaint();
            }
        }
    }

    fn exit_locations(&self) -> crate::app::resources::Locations {
        let mut locations = self.resources.clone();
        if let Some(draft) = &self.resource_draft {
            locations.voice_roots = draft.voice_roots.clone();
            locations.dictionary = draft.dictionary.clone();
            locations.show_portrait = draft.show_portrait;
        }
        locations
    }

    pub(crate) fn flush_settings(&mut self) {
        self.capture_settings(None, false);
        let locations = self
            .closing_settings
            .take()
            .unwrap_or_else(|| self.exit_locations());
        if let Err(error) = locations
            .validate()
            .and_then(|()| self.settings_state.flush(&locations))
        {
            self.error = Some(error);
        }
    }
}
