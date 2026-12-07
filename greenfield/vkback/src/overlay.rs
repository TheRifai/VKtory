//! The in-game performance panel (diagnostics, hidden by default). F8 shows or hides it; `VKB_OVERLAY=1` shows
//! it from the start.
//!
//! It shows what a player feels: frames the title made beside frames that reached the window (and why the others did
//! not), the frame times of the last second as a graph, the 1 % and 0.1 % lows and the longest frame of the last
//! minute, the card's busy share and memory use, textures refused for want of room, and pipelines made or waiting.
//!
//! Layers, kept apart so the present path can change under it: `Panel` collects the numbers and draws pixels on the
//! CPU ([`canvas`]); [`Panel::record`] is the only Vulkan part, a copy of those pixels into the window image after
//! the frame is composed. Hidden, a present costs a few relaxed atomic loads.
//!
//! The idea and the font (`overlay/font.rs`) come from larp ("CNF"), GPL-3.0-or-later; see CREDITS.md.

mod canvas;
mod font;
mod stats;
mod sysfs;

use crate::dev::{Buf, Dev};
use ash::vk;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

static VISIBLE: AtomicBool = AtomicBool::new(false);
/// Pipelines built, pipeline jobs waiting, textures refused for want of room (set by the stats step).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// How often the panel's pixels are drawn again.
const REDRAW: Duration = Duration::from_millis(250);

/// `VKB_OVERLAY` (option, default 0): `1` shows the panel from the start. Read once; any other value stops the start.
pub(crate) fn init() {
    let on = parse(crate::envc!("VKB_OVERLAY").ok()).unwrap_or_else(|e| panic!("{e}"));
    VISIBLE.store(on, Relaxed);
}

fn parse(v: Option<&str>) -> Result<bool, String> {
    match v {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(v) => Err(format!("VKB_OVERLAY={v:?}: must be 0 or 1")),
    }
}

/// Shows or hides the panel (the F8 key, any thread).
pub(crate) fn toggle() {
    VISIBLE.fetch_xor(true, Relaxed);
}

pub(crate) fn visible() -> bool {
    VISIBLE.load(Relaxed)
}

/// The renderer's counters, for the next drawing.
pub(crate) fn set_counts(built: u64, waiting: u64, refused: u64) {
    COUNTS[0].store(built, Relaxed);
    COUNTS[1].store(waiting, Relaxed);
    COUNTS[2].store(refused, Relaxed);
}

/// One presenter's panel: the frame record, the pixels and the upload buffer.
#[derive(Default)]
pub(crate) struct Panel {
    stats: stats::Frames,
    /// The upload buffer and the size of the picture in it.
    buf: Option<(Buf, u32, u32)>,
    drawn: Option<Instant>,
    sampler: Option<sysfs::Sampler>,
    /// Hidden at the last frame: the record starts again when the panel comes back.
    was_hidden: bool,
    /// A window format the panel cannot write was reported.
    refused_format: bool,
}

impl Panel {
    /// One title frame, `shown` or not. Called for every title present; hidden it only notes that it was.
    pub fn frame(&mut self, shown: bool) {
        if !visible() {
            self.was_hidden = true;
            // Its thread ends: nothing reads the card while the panel is hidden.
            self.sampler = None;
            return;
        }
        if std::mem::take(&mut self.was_hidden) {
            self.stats = stats::Frames::default();
            self.drawn = None;
        }
        self.stats.push(Instant::now(), shown);
    }

    /// Records the copy of the panel into `dst` (in TRANSFER_DST_OPTIMAL, just composed), top left. The caller
    /// guarantees the last submission that read the upload buffer has finished (the presenter's blit fence).
    pub unsafe fn record(&mut self, d: &Dev, cb: vk::CommandBuffer, dst: vk::Image, extent: vk::Extent2D, format: vk::Format, log: &mut dyn FnMut(&str)) {
        if !visible() {
            return;
        }
        let Some(pack) = canvas::packer(format) else {
            if !std::mem::replace(&mut self.refused_format, true) {
                log(&format!("vkback overlay: the window format {format:?} is not one the panel writes; no panel"));
            }
            return;
        };
        let scale = (extent.height / 1080).max(1);
        let (w, h) = (canvas::WIDTH * scale, canvas::HEIGHT * scale);
        let size = u64::from(w) * u64::from(h) * 4;
        if self.buf.as_ref().is_none_or(|b| (b.1, b.2) != (w, h)) {
            // SAFETY: the last submission that read the old buffer has finished (the caller's fence).
            unsafe { self.destroy(&d.dev) };
            match d.buffer(size, vk::BufferUsageFlags::TRANSFER_SRC, true) {
                Ok(b) => self.buf = Some((b, w, h)),
                Err(e) => {
                    log(&format!("vkback overlay: ERROR no upload buffer ({e}); panel hidden"));
                    VISIBLE.store(false, Relaxed);
                    return;
                }
            }
            self.drawn = None;
        }
        let Some((buf, ..)) = self.buf.as_ref() else { return };
        if self.drawn.is_none_or(|t| t.elapsed() >= REDRAW) {
            let sampler = self.sampler.get_or_insert_with(sysfs::Sampler::start);
            let [built, waiting, refused] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
            let picture = canvas::draw(&self.stats.summary(Instant::now()), &sampler.read(), built, waiting, refused, &crate::present::skip_counts());
            // SAFETY: the buffer is mapped, `size` bytes long, and not in use on the GPU (see above).
            let out = unsafe { std::slice::from_raw_parts_mut(buf.ptr.cast::<u32>(), (w * h) as usize) };
            canvas::scale_into(&picture, scale, pack, out);
            self.drawn = Some(Instant::now());
        }
        let after = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        let region = vk::BufferImageCopy::default()
            .buffer_row_length(w)
            .buffer_image_height(h)
            .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1))
            .image_extent(vk::Extent3D { width: w.min(extent.width), height: h.min(extent.height), depth: 1 });
        // SAFETY: `cb` is recording, `dst` is in TRANSFER_DST_OPTIMAL (the caller), the buffer holds
        // `w * h` texels and the copy is clipped to the image.
        unsafe {
            d.dev.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), &[after], &[], &[]);
            d.dev.cmd_copy_buffer_to_image(cb, buf.buf, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]);
        }
    }

    /// Frees the upload buffer. The device must no longer read it.
    pub unsafe fn destroy(&mut self, dev: &ash::Device) {
        if let Some((b, ..)) = self.buf.take() {
            // SAFETY: made by `Dev::buffer` on this device and no longer read (the caller).
            unsafe {
                dev.destroy_buffer(b.buf, None);
                dev.free_memory(b.mem, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_parsing_is_strict() {
        assert_eq!(parse(None), Ok(false));
        assert_eq!(parse(Some("0")), Ok(false));
        assert_eq!(parse(Some("1")), Ok(true));
        for bad in ["", "2", "on", " 1"] {
            assert!(parse(Some(bad)).is_err(), "{bad:?}");
        }
    }
}
