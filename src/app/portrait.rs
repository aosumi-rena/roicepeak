#[path = "portrait_state.rs"]
mod state;
#[path = "portrait_view.rs"]
mod view;
use crate::app::catalog::Voice;
use crate::app::style::{self, Icon};
use eframe::egui::{self, Color32, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};
pub use state::State;

pub const PANEL_WIDTH: f32 = 308.0;
pub const INSET: f32 = 24.0;
const CORNER_RADIUS: u8 = 8;

pub fn frame(panel: Rect) -> Rect {
    Rect::from_min_size(
        panel.min + Vec2::splat(INSET),
        (panel.size() - Vec2::splat(2.0 * INSET)).max(Vec2::ZERO),
    )
}

pub fn show(app: &mut crate::app::editor::EditorApp, ui: &mut Ui, panel: Rect) -> bool {
    let voice_and_block = app
        .selected()
        .and_then(|index| app.project.blocks.get(index))
        .and_then(|block| {
            app.catalog
                .identity_source(&block.narrator.identity)
                .zip(app.catalog.identity_metadata(&block.narrator.identity))
                .map(|(voice, metadata)| (voice, metadata, block))
        });
    let closed = if let Some((voice, metadata, block)) = voice_and_block {
        let emotion = app.portrait_state.selected_key(
            block,
            voice,
            metadata,
            app.project.narrator_settings.get(&block.narrator.identity),
        );
        let image = app.portrait_state.image(ui.ctx(), voice, &emotion);
        paint(
            ui,
            panel,
            Some(voice),
            image.as_ref(),
            &mut app.portrait_state.views,
            app.locale,
        )
    } else {
        paint(
            ui,
            panel,
            None,
            None,
            &mut app.portrait_state.views,
            app.locale,
        )
    };
    if let Some(problem) = app.portrait_state.views.take_problem() {
        app.error = Some(problem);
    }
    closed
}

pub(crate) fn raw_input(ctx: &egui::Context, input: &mut egui::RawInput) {
    view::raw_input(ctx, input);
}
fn paint(
    ui: &mut Ui,
    panel: Rect,
    voice: Option<&Voice>,
    image: Option<&state::Loaded>,
    views: &mut view::State,
    locale: crate::app::i18n::Locale,
) -> bool {
    let card = frame(panel);
    if card.width() <= 0.0 || card.height() <= 0.0 {
        return false;
    }
    ui.painter().rect_filled(
        card.translate(Vec2::splat(2.0)),
        CORNER_RADIUS,
        Color32::from_black_alpha(20),
    );
    ui.painter().rect_filled(
        card,
        CORNER_RADIUS,
        if image.is_some() {
            Color32::from_gray(202)
        } else {
            Color32::from_gray(217)
        },
    );
    let mut image_ui = ui.new_child(egui::UiBuilder::new().max_rect(card));
    image_ui.set_clip_rect(card.intersect(ui.clip_rect()));
    let (image_rect, menu_close) = views.show(
        ui,
        panel,
        voice.map(|voice| voice.name.as_str()),
        image.map(|image| &image.portrait),
        locale,
    );
    if let Some((image, rect)) = image.zip(image_rect).filter(|(_, rect)| rect.is_positive()) {
        let uv = |point: egui::Pos2| {
            egui::pos2(
                (point.x - rect.min.x) / rect.width(),
                (point.y - rect.min.y) / rect.height(),
            )
        };
        image_ui.set_clip_rect(image_ui.clip_rect().intersect(rect));
        egui::Image::from_bytes(image.uri.clone(), image.portrait.bytes.clone())
            .uv(Rect::from_min_max(uv(card.min), uv(card.max)))
            .corner_radius(CORNER_RADIUS)
            .paint_at(&image_ui, card);
    } else {
        crate::app::native_icons::paint(
            &image_ui,
            Rect::from_center_size(card.center(), Vec2::new(40.0, 57.0)),
            Icon::Person,
            Color32::from_gray(158),
            false,
            false,
        );
    }
    ui.painter().rect_stroke(
        card,
        CORNER_RADIUS,
        Stroke::new(1.0, Color32::from_gray(217)),
        StrokeKind::Inside,
    );
    let close = Rect::from_min_size(
        panel.min + Vec2::new(panel.width() - 64.0, 32.0),
        Vec2::splat(32.0),
    );
    let response = ui.interact(close, ui.id().with("close-portrait"), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Close")
    });
    if response.hovered() || response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(close, 4, Color32::from_black_alpha(13));
    }
    let color = voice.map_or(style::TEXT, |voice| {
        let [r, g, b] = voice.color;
        Color32::from_rgba_unmultiplied(r, g, b, 204)
    });
    paint_close(ui, close, color);
    menu_close || response.clicked()
}

fn paint_close(ui: &Ui, rect: Rect, color: Color32) {
    let paint =
        |rect, tint| crate::app::native_icons::paint(ui, rect, Icon::Close, tint, false, false);
    let halo = Color32::from_white_alpha(51);
    for index in 0..8 {
        let direction = Vec2::angled(index as f32 * std::f32::consts::FRAC_PI_4);
        paint(rect.translate(direction * 1.8), halo);
    }
    paint(rect, Color32::WHITE);
    paint(rect, color);
}
