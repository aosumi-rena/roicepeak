use crate::app::{editor::script_layout, style};
use eframe::egui::{
    self, Align2, Color32, Key, Rect, Sense, Ui, WidgetInfo,
    accesskit::{Action, ActionData},
    pos2,
};

pub(super) fn show(ui: &mut Ui, bar: Rect, label: &str, percent: &mut f32) {
    const STEP: f32 = 0.05;
    let right = bar.right().floor() - 12.0;
    let control = Rect::from_min_max(pos2(right - 108.0, bar.top()), pos2(right, bar.bottom()));
    let label_rect = Rect::from_min_max(
        pos2(control.left() - 88.0, bar.top()),
        control.left_bottom(),
    );
    let label_id = ui.id().with("output-volume-label");
    ui.interact(label_rect, label_id, Sense::hover())
        .widget_info(|| WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    ui.painter().text(
        pos2(label_rect.right() - 5.0, label_rect.center().y),
        Align2::RIGHT_CENTER,
        label,
        style::font(script_layout::font_em(script_layout::DEFAULT_POINTS)),
        Color32::WHITE,
    );

    let travel = control.x_range().shrink(12.0);
    let mut response = ui.interact(
        control,
        ui.id().with("output-volume"),
        Sense::click_and_drag(),
    );
    let mut gain = *percent / 100.0;
    if let Some(pointer) = response.interact_pointer_pos() {
        gain = egui::remap_clamp(pointer.x, travel, 0.0..=1.0);
    }
    let focused = response.has_focus();
    let hovered = response.hovered();
    ui.input_mut(|input| {
        let mut steps = input.num_accesskit_action_requests(response.id, Action::Increment) as i32
            - input.num_accesskit_action_requests(response.id, Action::Decrement) as i32;
        if focused {
            steps += i32::from(input.consume_key(egui::Modifiers::NONE, Key::ArrowRight));
            steps -= i32::from(input.consume_key(egui::Modifiers::NONE, Key::ArrowLeft));
        }
        gain += steps as f32 * STEP;
        if hovered && !input.pointer.any_down() {
            for event in &input.events {
                if let egui::Event::MouseWheel { unit, delta, .. } = event {
                    let distance = if delta.y.abs() >= delta.x.abs() {
                        delta.y
                    } else {
                        -delta.x
                    };
                    let distance = match unit {
                        egui::MouseWheelUnit::Line => {
                            crate::app::inspector_scroll::line_wheel_delta(distance)
                        }
                        egui::MouseWheelUnit::Point => distance / 256.0,
                        egui::MouseWheelUnit::Page => distance,
                    };
                    if distance.is_finite() && distance != 0.0 {
                        let ticks = (distance.abs() * 0.15 / STEP).round().max(1.0);
                        gain = (gain + distance.signum() * ticks * STEP).clamp(0.0, 1.0);
                    }
                }
            }
        }
        for request in input.accesskit_action_requests(response.id, Action::SetValue) {
            if let Some(ActionData::NumericValue(value)) = request.data
                && value.is_finite()
            {
                gain = value as f32;
            }
        }
    });
    let value = (gain.clamp(0.0, 1.0) / STEP).round() * (STEP * 100.0);
    if value != *percent {
        *percent = value;
        response.mark_changed();
    }
    let gain = value / 100.0;
    response.widget_info(|| WidgetInfo::slider(true, gain as f64, label));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(1.0);
        node.set_numeric_value_step(0.05);
        node.add_action(Action::SetValue);
        if gain < 1.0 {
            node.add_action(Action::Increment);
        }
        if gain > 0.0 {
            node.add_action(Action::Decrement);
        }
    });

    let center = pos2(egui::lerp(travel, gain), control.center().y);
    let track = Rect::from_min_max(
        pos2(control.left() + 4.0, center.y - 1.0),
        pos2(control.right() - 4.0, center.y + 1.0),
    );
    let painter = ui.painter();
    painter.rect_filled(track, 0, Color32::from_rgb(135, 135, 140));
    painter.rect_filled(
        Rect::from_min_max(track.min, pos2(center.x, track.bottom())),
        0,
        Color32::WHITE,
    );
    painter.circle_filled(center, 8.0, Color32::WHITE);
    painter.circle_filled(center, 6.0, style::BAR);
}
