//! The card's busy share and memory use from amdgpu's sysfs files, read by a thread of its own: the busy read asks
//! the card's firmware and can take milliseconds, which the renderer must not wait for.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Default)]
pub(super) struct Card {
    /// Percent, and bytes; `None` where the file is not there.
    pub busy: Option<u64>,
    pub vram: Option<(u64, u64)>,
    pub gtt: Option<(u64, u64)>,
}

/// The sampling thread; it ends when this is dropped.
pub(super) struct Sampler(Arc<Mutex<Card>>);

impl Sampler {
    pub fn start() -> Sampler {
        let shared = Arc::new(Mutex::new(Card::default()));
        let weak = Arc::downgrade(&shared);
        // A failed spawn leaves the card's lines empty; the panel works without them.
        let _ = std::thread::Builder::new().name("vkback-overlay".into()).spawn(move || {
            let Some(dir) = card(Path::new("/sys/class/drm")) else { return };
            while let Some(shared) = weak.upgrade() {
                let pair = |used: &str, total: &str| Some((number(&dir.join(used))?, number(&dir.join(total))?));
                let now = Card { busy: number(&dir.join("gpu_busy_percent")), vram: pair("mem_info_vram_used", "mem_info_vram_total"), gtt: pair("mem_info_gtt_used", "mem_info_gtt_total") };
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = now;
                drop(shared);
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        Sampler(shared)
    }

    pub fn read(&self) -> Card {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn number(p: &Path) -> Option<u64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

/// The device directory of the card with the most video memory: the discrete card beside an integrated one.
fn card(root: &Path) -> Option<PathBuf> {
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path().join("device"))
        .filter_map(|d| Some((number(&d.join("mem_info_vram_total"))?, d)))
        .max_by_key(|c| c.0)
        .map(|c| c.1)
}
