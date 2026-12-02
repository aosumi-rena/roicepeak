use eframe::egui;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, SystemTime},
};

type Stamp = Option<(u64, SystemTime)>;

fn stamp(path: &Path) -> Stamp {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

#[derive(Clone, Debug, Default)]
pub(in crate::app) struct Snapshot(Option<BTreeMap<PathBuf, Stamp>>);

impl Snapshot {
    pub(super) fn new(enabled: bool) -> Self {
        Self(enabled.then(BTreeMap::new))
    }

    pub(super) fn record(&mut self, path: &Path) {
        if let Some(paths) = &mut self.0
            && !paths.contains_key(path)
        {
            paths.insert(path.to_owned(), stamp(path));
        }
    }

    pub(in crate::app) fn monitor(self, ctx: &egui::Context) -> Option<Monitor> {
        let mut paths = self.0.filter(|paths| !paths.is_empty())?;
        let interval = Duration::from_secs(4).max(Duration::from_millis(16 * paths.len() as u64));
        let (until_drop, run) = mpsc::channel::<()>();
        let (notify, changes) = mpsc::sync_channel(1);
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("roicepeak-catalog-watch".into())
            .spawn(move || {
                while matches!(
                    run.recv_timeout(interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    let mut changed = false;
                    for (path, previous) in &mut paths {
                        let current = stamp(path);
                        if current != *previous {
                            *previous = current;
                            changed = true;
                        }
                    }
                    if changed && notify.try_send(()).is_ok() {
                        ctx.request_repaint();
                    }
                }
            })
            .ok()?;
        Some(Monitor {
            changes,
            _until_drop: until_drop,
        })
    }
}

pub(in crate::app) struct Monitor {
    changes: Receiver<()>,
    _until_drop: Sender<()>,
}

impl Monitor {
    pub(in crate::app) fn changed(&self) -> bool {
        self.changes.try_recv().is_ok()
    }
}
