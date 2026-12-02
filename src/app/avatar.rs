use eframe::egui;
use std::{
    cell::RefCell,
    collections::VecDeque,
    sync::{Arc, LazyLock, OnceLock, mpsc},
    thread,
};

type Job = Box<dyn FnOnce() + Send>;
type TextureSlot = Arc<OnceLock<Option<egui::TextureHandle>>>;

static WORKER: LazyLock<Option<mpsc::SyncSender<Job>>> = LazyLock::new(|| {
    let (send, jobs) = mpsc::sync_channel::<Job>(16);
    thread::Builder::new()
        .name("roicepeak-avatar".into())
        .spawn(move || {
            for job in jobs {
                job();
            }
        })
        .ok()?;
    Some(send)
});

struct Source {
    bytes: Arc<[u8]>,
    decoded: OnceLock<Option<Arc<egui::ColorImage>>>,
}

impl Source {
    fn pixels(&self, size: [u32; 2]) -> Option<Arc<egui::ColorImage>> {
        let original = self
            .decoded
            .get_or_init(|| {
                let rgba = image::load_from_memory(&self.bytes).ok()?.into_rgba8();
                let size = [rgba.width() as usize, rgba.height() as usize];
                Some(Arc::new(egui::ColorImage::from_rgba_unmultiplied(
                    size,
                    rgba.as_raw(),
                )))
            })
            .as_ref()?;
        let width = size[0].min(original.width() as u32);
        let height = size[1].min(original.height() as u32);
        if original.size == [width as usize, height as usize] {
            return Some(original.clone());
        }
        let rgba = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
            original.width() as u32,
            original.height() as u32,
            original.as_raw(),
        )?;
        let small =
            image::imageops::resize(&rgba, width, height, image::imageops::FilterType::Triangle);
        Some(Arc::new(egui::ColorImage::from_rgba_premultiplied(
            [width as usize, height as usize],
            small.as_raw(),
        )))
    }
}

pub(in crate::app) struct Avatar {
    pub(super) uri: String,
    source: Arc<Source>,
    textures: RefCell<VecDeque<([u32; 2], TextureSlot)>>,
}

impl Avatar {
    pub(super) fn new(uri: String, bytes: Arc<[u8]>) -> Self {
        Self {
            uri,
            source: Arc::new(Source {
                bytes,
                decoded: OnceLock::new(),
            }),
            textures: Default::default(),
        }
    }

    fn request(&self, ctx: &egui::Context, size: [u32; 2]) -> Option<TextureSlot> {
        let worker = WORKER.as_ref()?;
        let slot = Arc::new(OnceLock::new());
        let target = Arc::downgrade(&slot);
        let source = self.source.clone();
        let ctx = ctx.clone();
        let name = format!("{}@{}x{}", self.uri, size[0], size[1]);
        worker
            .try_send(Box::new(move || {
                if let Some(slot) = target.upgrade() {
                    let texture = source
                        .pixels(size)
                        .map(|pixels| ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR));
                    let _ = slot.set(texture);
                }
                ctx.request_repaint();
            }))
            .ok()?;
        Some(slot)
    }

    pub(super) fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        if !ui.is_visible() || !rect.intersect(ui.clip_rect()).is_positive() {
            return;
        }
        let scale = 2.0 * ui.pixels_per_point();
        let size = [
            (rect.width() * scale).round().max(1.0) as u32,
            (rect.height() * scale).round().max(1.0) as u32,
        ];
        let mut textures = self.textures.borrow_mut();
        let slot = if let Some(index) = textures.iter().position(|(key, _)| *key == size) {
            textures.remove(index).unwrap().1
        } else if let Some(slot) = self.request(ui.ctx(), size) {
            slot
        } else {
            return;
        };
        if let Some(Some(texture)) = slot.get() {
            egui::Image::new(texture)
                .corner_radius(rect.width() * 0.5)
                .paint_at(ui, rect);
        }
        textures.push_front((size, slot));
        textures.truncate(8);
    }
}
