#[path = "icon_assets.rs"]
mod assets;
use crate::app::style::Icon;
use assets::Asset;
use eframe::egui::{Color32, Image, Rect, Ui, include_image};
use std::sync::{Arc, OnceLock};

macro_rules! svg {
    ($name:literal) => {
        Image::new(include_image!(concat!(
            "../../assets/icons/",
            $name,
            ".svg"
        )))
    };
}

macro_rules! recolored_svg {
    ($name:literal, $from:literal, $to:literal) => {{
        static BYTES: OnceLock<Arc<[u8]>> = OnceLock::new();
        let bytes = BYTES.get_or_init(|| {
            include_str!(concat!("../../assets/icons/", $name, ".svg"))
                .replace(
                    concat!("fill=\"", $from, "\""),
                    concat!("fill=\"", $to, "\""),
                )
                .into_bytes()
                .into()
        });
        Image::from_bytes(
            concat!("bytes://icons/recolored/", $name, ".svg"),
            bytes.clone(),
        )
    }};
}

pub fn paint(ui: &Ui, rect: Rect, icon: Icon, color: Color32, selected: bool, over: bool) {
    let over = over && ui.is_enabled();
    let asset = match icon {
        Icon::Menu => Asset::natural(svg!("menu"), 19., 18.)
            .bounds([8., 3., 4., 13.], [8.39648, 3., 3.00002, 13.]),
        Icon::Book => Asset::natural(svg!("dictionary"), 19., 18.)
            .bounds([2., 1., 15., 17.], [2.89648, 1.5, 14.00002, 16.]),
        Icon::Find => Asset::natural(svg!("search"), 24., 24.)
            .bounds([3., 4., 17., 17.], [3., 4., 16.0938, 16.125]),
        Icon::Volume => Asset::natural(svg!("volume"), 33., 32.)
            .bounds([7., 8., 18., 16.], [7.09277, 8.9375, 17.00003, 14.1563]),
        Icon::Loop => Asset::natural(svg!("loop"), 24., 24.)
            .bounds([2., 2., 20., 21.], [2.5, 2.16992, 19., 20.41018]),
        Icon::Speed => Asset::natural(svg!("speed"), 32., 32.),
        Icon::Pitch => Asset::natural(svg!("pitch"), 32., 32.),
        Icon::Pause => Asset::natural(svg!("pause-length"), 32., 32.),
        Icon::Emotion => Asset::natural(svg!("emotion"), 32., 32.),
        Icon::Previous => Asset::natural(svg!("rewind"), 32., 32.),
        Icon::Play => Asset::natural(svg!("play"), 32., 32.),
        Icon::Next => Asset::natural(svg!("forward"), 32., 32.),
        Icon::Undo => Asset::natural(svg!("undo"), 32., 32.),
        Icon::Redo => Asset::natural(svg!("redo"), 32., 32.),
        Icon::Delete => {
            Asset::natural(svg!("delete"), 14., 17.).bounds([0., 0., 14., 17.], [0., 0.5, 14., 16.])
        }
        Icon::BlockLoop => Asset::natural(svg!("block-loop"), 24., 24.)
            .bounds([4., 3., 16., 18.], [4., 3.5078125, 16., 16.984362]),
        Icon::PresetMore => {
            Asset::natural(recolored_svg!("preset-more", "black", "#666666"), 24., 24.)
                .bounds([10., 5., 4., 13.], [10.5, 5., 3., 13.])
        }
        Icon::Accent => Asset::mode(
            [
                svg!("accent"),
                svg!("accent-hover"),
                svg!("accent-selected"),
                svg!("accent-selected-hover"),
            ],
            selected,
            over,
        ),
        Icon::Intonation => Asset::mode(
            [
                svg!("intonation"),
                svg!("intonation-hover"),
                svg!("intonation-selected"),
                svg!("intonation-selected-hover"),
            ],
            selected,
            over,
        ),
        Icon::Duration => Asset::mode(
            [
                svg!("duration"),
                svg!("duration-hover"),
                svg!("duration-selected"),
                svg!("duration-selected-hover"),
            ],
            selected,
            over,
        ),
        Icon::Person => Asset::natural(svg!("portrait-placeholder"), 40., 57.),
        Icon::Close => {
            return Asset::natural(svg!("portrait-close"), 32., 32.).paint(ui, rect, color);
        }
        Icon::PortraitExpand => {
            return Asset::natural(
                recolored_svg!("portrait-expand", "#000000", "#ffffff"),
                16.,
                16.,
            )
            .paint(ui, rect, color);
        }
        Icon::Clear => {
            return Asset::natural(svg!("clear"), 24., 24.).paint(
                ui,
                rect,
                Color32::from_gray(102),
            );
        }
        Icon::Clock => Asset::natural(svg!("clock"), 14., 14.),
        Icon::Up => Asset::natural(svg!("chevron-up"), 24., 24.)
            .bounds([5., 7., 14., 9.], [5.234375, 7.7578125, 13.5078, 7.5078373]),
        Icon::Down => Asset::natural(svg!("chevron-down"), 24., 24.)
            .bounds([5., 9., 14., 9.], [5.234375, 9.7578125, 13.5078, 7.5078373]),
    };
    asset.paint(ui, rect, Color32::WHITE);
}

pub fn paint_dialog(ui: &Ui, rect: Rect, icon: Icon) {
    let asset = match icon {
        Icon::Find => Asset::natural(svg!("dialog-search"), 17., 17.),
        Icon::Undo => {
            return Asset::natural(svg!("undo"), 32., 32.).paint(ui, rect, Color32::from_gray(102));
        }
        Icon::Close => Asset::natural(svg!("close"), 24., 24.),
        _ => return paint(ui, rect, icon, Color32::WHITE, false, false),
    };
    asset.paint(ui, rect, Color32::WHITE);
}

pub fn paint_reset(ui: &Ui, rect: Rect) {
    Asset::natural(recolored_svg!("reset", "black", "#666666"), 12., 13.).paint(
        ui,
        rect,
        Color32::WHITE,
    );
}
