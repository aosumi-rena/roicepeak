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

fn selected_image<'a>(
    ctx: &egui::Context,
    block: Option<usize>,
    project: &crate::app::document::Project,
    catalog: &'a crate::app::catalog::Catalog,
    state: &mut State,
) -> Option<(&'a Voice, Option<state::Loaded>)> {
    let block = project.blocks.get(block?)?;
    let id = &block.narrator.identity;
    let voice = catalog.identity_source(id)?;
    let key = state.selected_key(
        block,
        voice,
        catalog.identity_metadata(id)?,
        project.narrator_settings.get(id),
    );
    Some((voice, state.image(ctx, voice, &key)))
}

pub fn show(app: &mut crate::app::editor::EditorApp, ui: &mut Ui, panel: Rect) -> bool {
    let selected = selected_image(
        ui.ctx(),
        app.selected(),
        &app.project,
        &app.catalog,
        &mut app.portrait_state,
    );
    let closed = paint(
        ui,
        panel,
        selected.as_ref().map(|(voice, _)| *voice),
        selected.as_ref().and_then(|(_, image)| image.as_ref()),
        &mut app.portrait_state.views,
        app.locale,
    );
    if let Some(problem) = app.portrait_state.views.take_problem() {
        app.error = Some(problem);
    }
    closed
}

pub const BANNER_HEIGHT: f32 = 128.0;

pub fn banner(app: &mut crate::app::editor::EditorApp, ui: &mut Ui, rect: Rect) -> bool {
    let selected = selected_image(
        ui.ctx(),
        app.selected(),
        &app.project,
        &app.catalog,
        &mut app.portrait_state,
    );
    let image = selected.as_ref().and_then(|(_, image)| image.as_ref());
    let radius = egui::CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    let inner = Rect::from_min_max(rect.min + Vec2::splat(1.0), rect.max - Vec2::new(1.0, 0.0));
    ui.painter()
        .rect_filled(inner, radius, Color32::from_gray(217));
    if let Some(image) = image {
        let portrait = &image.portrait;
        let size = Vec2::new(portrait.pixel_size[0] as f32, portrait.pixel_size[1] as f32);
        let source = Rect::from_min_size(egui::Pos2::ZERO, size);
        let region = portrait
            .side_panel_region
            .and_then(|[x, y, w, h]| {
                let crop = Rect::from_min_size(
                    egui::pos2(x as f32, y as f32),
                    Vec2::new(w as f32, h as f32),
                )
                .intersect(source);
                crop.is_positive().then_some(crop)
            })
            .unwrap_or(source);
        let scale = (inner.width() / region.width()).max(inner.height() / region.height());
        let crop = Rect::from_center_size(region.center(), inner.size() / scale);
        let uv = |point: egui::Pos2| egui::pos2(point.x / size.x, point.y / size.y);
        egui::Image::from_bytes(image.uri.clone(), portrait.bytes.clone())
            .uv(Rect::from_min_max(uv(crop.min), uv(crop.max)))
            .corner_radius(radius)
            .paint_at(ui, inner);
    } else {
        crate::app::native_icons::paint(
            ui,
            Rect::from_center_size(inner.center(), Vec2::new(40.0, 57.0)),
            Icon::Person,
            style::TEXT,
            false,
            false,
        );
    }
    let button = Rect::from_min_size(
        egui::pos2(rect.right() - 36.0, rect.top() + 6.0),
        Vec2::splat(30.0),
    );
    let response = ui.interact(button, ui.id().with("expand-portrait"), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), "Expand portrait")
    });
    if response.hovered() {
        ui.painter()
            .rect_filled(button, 4, Color32::from_black_alpha(13));
    }
    let color = selected.map_or(style::TEXT, |(voice, _)| {
        Color32::from_rgb(voice.color[0], voice.color[1], voice.color[2])
    });
    paint_overlay(ui, button, Icon::PortraitExpand, color);
    response.clicked()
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
    paint_overlay(ui, close, Icon::Close, color);
    menu_close || response.clicked()
}

fn paint_overlay(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    let paint = |rect, tint| crate::app::native_icons::paint(ui, rect, icon, tint, false, false);
    let halo = Color32::from_white_alpha(51);
    for index in 0..8 {
        let direction = Vec2::angled(index as f32 * std::f32::consts::FRAC_PI_4);
        paint(rect.translate(direction * 1.8), halo);
    }
    paint(rect, Color32::WHITE);
    paint(rect, color);
}
