use eframe::egui::{Color32, Image, Pos2, Rect, Ui, Vec2};

#[derive(Clone, Copy)]
enum Layout {
    Natural,
    Bounds([f32; 4], [f32; 4]),
    Mode([f32; 4]),
}

pub(super) struct Asset {
    image: Image<'static>,
    viewport: Vec2,
    layout: Layout,
}

impl Asset {
    pub(super) fn natural(image: Image<'static>, width: f32, height: f32) -> Self {
        Self {
            image,
            viewport: Vec2::new(width, height),
            layout: Layout::Natural,
        }
    }

    pub(super) fn bounds(mut self, component: [f32; 4], drawing: [f32; 4]) -> Self {
        self.layout = Layout::Bounds(component, drawing);
        self
    }

    pub(super) fn mode(images: [Image<'static>; 4], selected: bool, over: bool) -> Self {
        let [idle, hover, active, active_hover] = images;
        let (image, size, bounds) = match (selected, over) {
            (false, false) => (idle, 36., [0., 0., 37., 37.]),
            (false, true) => (hover, 66., [15., 13., 36., 36.]),
            (true, false) => (active, 66., [15., 13., 36., 36.]),
            (true, true) => (active_hover, 36., [0., 0., 36., 36.]),
        };
        Self {
            image,
            viewport: Vec2::splat(size),
            layout: Layout::Mode(bounds),
        }
    }

    pub(super) fn paint(self, ui: &Ui, slot: Rect, tint: Color32) {
        if !slot.is_positive() || !ui.is_rect_visible(slot) {
            return;
        }
        let (component, drawing) = match self.layout {
            Layout::Natural => {
                let bounds = Rect::from_min_size(Pos2::ZERO, self.viewport);
                (bounds, bounds)
            }
            Layout::Bounds(component, drawing) => (bounds(component), bounds(drawing)),
            Layout::Mode(component) => (bounds(component), bounds(component)),
        };
        let space = (slot.size() - component.size()) * 0.5;
        let offset = Vec2::new(space.x.trunc(), space.y.trunc());
        let target = Rect::from_min_max(slot.min + offset, slot.max - offset);
        let (origin, scale) = if matches!(self.layout, Layout::Mode(_)) {
            (target.min - component.min.to_vec2(), 1.)
        } else {
            let scale = (target.width() / drawing.width()).min(target.height() / drawing.height());
            (target.center() - drawing.center().to_vec2() * scale, scale)
        };
        let tint = if ui.is_enabled() {
            tint
        } else {
            tint.gamma_multiply(0.3)
        };
        self.image
            .tint(tint)
            .paint_at(ui, Rect::from_min_size(origin, self.viewport * scale));
    }
}

fn bounds([x, y, width, height]: [f32; 4]) -> Rect {
    Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, height))
}
