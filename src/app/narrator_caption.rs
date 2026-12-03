use super::PickerKind;
use crate::app::style;
use eframe::egui::{self, Color32, Rect, Ui, Vec2, pos2};
use std::sync::Arc;

pub(super) fn scale_text(galley: &mut Arc<egui::Galley>, scale: f32) {
    if scale == 1.0 {
        return;
    }
    let galley = Arc::make_mut(galley);
    for row in &mut galley.rows {
        row.pos.x *= scale;
        let row = Arc::make_mut(&mut row.row);
        for vertex in &mut row.visuals.mesh.vertices {
            vertex.pos.x *= scale;
        }
        row.visuals.mesh_bounds.min.x *= scale;
        row.visuals.mesh_bounds.max.x *= scale;
    }
    galley.rect.min.x *= scale;
    galley.rect.max.x *= scale;
    galley.mesh_bounds.min.x *= scale;
    galley.mesh_bounds.max.x *= scale;
}

pub(crate) fn show(
    ui: &Ui,
    rect: Rect,
    name: &str,
    color: Color32,
    kind: PickerKind,
    has_avatar: bool,
) {
    if !rect.is_positive() {
        return;
    }
    let avatar = rect.width().min(rect.height());
    let gap = if has_avatar {
        8.0_f32.min(rect.width() - avatar)
    } else {
        0.0
    };
    let left = rect.left() + avatar + gap + 3.0;
    let inside = (rect.width() - avatar - gap - 6.0).max(0.0);
    let arrow_slot = inside.min(22.0);
    let width = (inside - arrow_slot - 8.0).max(0.0);
    let label = Rect::from_min_size(
        pos2(left + 4.0, rect.top() + 3.0),
        Vec2::new(width, (rect.height() - 5.0).max(0.0)),
    );
    let mut ink = 0.0;
    if label.is_positive() && !name.is_empty() {
        let mut job =
            egui::text::LayoutJob::simple_singleline(name.into(), style::font(23.0 / 1.48), color);
        job.sections[0].format.extra_letter_spacing = 0.03 * 23.0;
        const SCALE: f32 = 1.05;
        const MIN_SCALE: f32 = SCALE * 0.7;
        job.wrap = egui::text::TextWrapping::truncate_at_width(width / MIN_SCALE);
        let mut galley = ui.painter().layout_job(job);
        let scale = (width / galley.size().x.max(1.0)).clamp(MIN_SCALE, SCALE);
        scale_text(&mut galley, scale);
        ink = galley.mesh_bounds.width().clamp(0.0, width);
        ui.painter()
            .with_clip_rect(label.intersect(ui.clip_rect()))
            .galley(
                pos2(label.left(), label.center().y - galley.size().y * 0.5),
                galley,
                color,
            );
    }
    let arrow_w = (arrow_slot - 10.0).max(0.0);
    if arrow_w > 0.0 {
        let x = match kind {
            PickerKind::Block => left + inside - arrow_slot + 5.0,
            PickerKind::Inspector => label.left() + 10.0 + ink.floor(),
        };
        let y = rect.top() + 4.0 + ((rect.height() - 10.0) * 0.5).floor();
        arrow(ui, rect, x, y, arrow_w);
    }
}

pub(crate) fn centered(ui: &Ui, rect: Rect, name: &str, color: Color32) {
    let available = (rect.width() - 36.0).max(1.0);
    let mut job = egui::text::LayoutJob::simple_singleline(name.into(), style::font(16.0), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(available);
    let label = ui.painter().layout_job(job);
    let left = rect.center().x - (label.size().x + 20.0) * 0.5;
    let x = left + label.size().x + 8.0;
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(
            pos2(left, rect.center().y - label.size().y * 0.5),
            label,
            color,
        );
    arrow(ui, rect, x, rect.center().y - 2.0, 12.0);
}

fn arrow(ui: &Ui, rect: Rect, x: f32, y: f32, arrow_w: f32) {
    let mut mesh = egui::Mesh::default();
    for (dx, dy) in [
        (1.0, 0.0),
        (6.0, 4.0),
        (11.0, 0.0),
        (12.0, 1.0),
        (6.5, 6.0),
        (5.5, 6.0),
        (0.0, 1.0),
    ] {
        mesh.colored_vertex(
            pos2(x + dx * arrow_w / 12.0, y + dy),
            Color32::from_gray(179),
        );
    }
    for [a, b, c] in [[1, 2, 3], [1, 3, 4], [1, 4, 5], [1, 5, 6], [1, 6, 0]] {
        mesh.add_triangle(a, b, c);
    }
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .add(egui::Shape::mesh(mesh));
}
