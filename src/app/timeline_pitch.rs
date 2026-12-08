use super::mora::Mora;
use crate::app::{
    document::Block,
    i18n::{Locale, tr},
};
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Ui};
use roicepeak::syllable_pitch::LIMIT_CENTS;

fn reference(code: u32) -> Option<[f32; 3]> {
    if let Some(variety) = roicepeak::speech_frontend::Language::from_token_id(code >> 16)
        && let Some(key) = roicepeak::speech_frontend::regional::tone_key(variety, code)
        && let Some(contour) = key.strip_prefix(['C', 'D'])
    {
        let levels = contour.as_bytes();
        let level = |i: usize| (f32::from(levels[i] - b'1') - 2.) * 150.;
        let middle = (level((levels.len() - 1) / 2) + level(levels.len() / 2)) * 0.5;
        return Some([level(0), middle, level(levels.len() - 1)]);
    }
    Some(match code {
        0x3001 | 0x5001 => [300., 300., 300.],
        0x3002 | 0x5002 => [-150., 0., 300.],
        0x3003 => [-100., -350., 0.],
        0x3004 => [350., 50., -300.],
        0x5003 => [0.; 3],
        0x5004 => [-150., -250., -350.],
        0x5005 => [-300., -150., 50.],
        0x5006 => [-200.; 3],
        _ => return None,
    })
}

pub(super) fn syllable(
    ui: &Ui,
    block: &mut Block,
    mora: &Mora,
    cell: Rect,
    card: Rect,
    color: Color32,
    enabled: bool,
    drag: Option<(Pos2, Pos2)>,
    reset: bool,
    locale: Locale,
) {
    if !mora.has_nucleus {
        return;
    }
    let plot = Rect::from_min_max(
        egui::pos2(cell.left(), card.top() + 64.),
        egui::pos2(cell.right(), card.top() + 127.),
    );
    if mora.pitch_measured && mora.raw_pitch.is_none() {
        let center = plot.center();
        ui.painter().line_segment(
            [center - egui::vec2(4., 0.), center + egui::vec2(4., 0.)],
            Stroke::new(1., Color32::GRAY),
        );
        if ui.rect_contains_pointer(plot) {
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                ui.layer_id(),
                ui.id().with("pitch-value"),
                center,
            )
            .show(|ui| {
                ui.label(tr(locale, "有声音なし", "No voiced pitch"));
            });
        }
        return;
    }
    let baseline = mora.raw_pitch.or_else(|| reference(mora.code));
    let auto = baseline.unwrap_or([0.; 3]);
    let mut delta = mora.pitch_curve;
    let nearest = |x: f32| {
        ((x - plot.left()) * 3. / plot.width())
            .floor()
            .clamp(0., 2.) as usize
    };
    let range = f32::from(LIMIT_CENTS);
    let point = |k: usize, cents: f32| {
        egui::pos2(
            plot.left() + (k as f32 + 0.5) * plot.width() / 3.,
            plot.center().y - (cents / range).clamp(-1., 1.) * plot.height() * 0.5,
        )
    };
    if let Some((origin, pointer)) = drag
        && origin.x >= plot.left()
        && origin.x < plot.right()
    {
        let k = nearest(origin.x);
        let target = (plot.center().y - pointer.y.clamp(plot.top(), plot.bottom())) * 2. * range
            / plot.height();
        delta[k] = if reset {
            0
        } else {
            (((target - auto[k]) / 25.).round() * 25.).clamp(-range, range) as i16
        };
        mora.pitch_knot(block, k, delta[k]);
    }
    let painter = ui.painter();
    let hover = ui.rect_contains_pointer(plot.expand2(egui::vec2(0., 3.)));
    if hover || delta != [0; 3] {
        for cents in [-600., 0., 600.] {
            let y = point(1, cents).y;
            painter.hline(
                plot.left() + 2. ..=plot.right() - 2.,
                y,
                Stroke::new(0.5, Color32::from_gray(220)),
            );
        }
    }
    let path: [_; 3] = std::array::from_fn(|k| point(k, auto[k] + f32::from(delta[k])));
    if delta != [0; 3] && baseline.is_some() {
        for k in 0..2 {
            painter.line_segment(
                [point(k, auto[k]), point(k + 1, auto[k + 1])],
                Stroke::new(1., Color32::from_gray(190)),
            );
        }
    }
    let stroke = Stroke::new(1.4, color);
    for k in 0..2 {
        painter.line_segment([path[k], path[k + 1]], stroke);
    }
    for k in 0..3 {
        if delta[k] == 0 {
            painter.circle(path[k], 2.8, Color32::WHITE, stroke);
        } else {
            painter.circle_filled(path[k], 3.3, color);
        }
    }
    if hover
        && enabled
        && let Some(pointer) = ui.input(|i| i.pointer.hover_pos())
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
        let k = nearest(pointer.x);
        let title = match k {
            0 => tr(locale, "開始", "Start"),
            1 => tr(locale, "中央", "Middle"),
            _ => tr(locale, "終了", "End"),
        };
        let basis = if mora.raw_pitch.is_some() {
            tr(locale, "音声のピッチ", "Voice pitch")
        } else if baseline.is_some() {
            tr(locale, "声調の目安", "Tone guide")
        } else {
            tr(locale, "相対ピッチ", "Relative pitch")
        };
        egui::Tooltip::always_open(
            ui.ctx().clone(),
            ui.layer_id(),
            ui.id().with("pitch-value"),
            path[k],
        )
        .show(|ui| {
            ui.label(format!(
                "{title} · {basis} · {:+.2} st",
                (auto[k] + f32::from(delta[k])) / 100.
            ));
            if delta[k] != 0 {
                ui.label(format!(
                    "{} {:+.2} st",
                    tr(locale, "調整量", "Adjustment"),
                    f32::from(delta[k]) / 100.
                ));
            }
            ui.label(tr(
                locale,
                "ドラッグで調整、ダブルクリックで自動に戻す",
                "Drag to adjust. Double-click to reset.",
            ));
        });
    }
}
