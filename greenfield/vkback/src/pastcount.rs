//! Counts translated shaders keep for the host in small host-visible buffers of one layout
//! (victory-shader `FLAT_PAST_TABLE`, `FLAT_PAST_ENTRIES`): dword 0 a count, dwords 1-2 a recent value
//! (low, high), and from byte `FLAT_PAST_TABLE` on a table of four-dword entries by container id
//! (count, id, value low, high). Two such counts, each a rule-32 error when it moves (`umem::loud`):
//!
//! - accesses by address at or past the title window's end (flatviews.rs, slot `mem_base + FLAT_PAST`);
//! - view indices at or past the heap's end, read as the reserve slot's null (the view clamp of
//!   victory-shader `set_vkback_host`; `layout::view_past_slot`; compute programs only, and only when
//!   they were translated with `VICTORY_VIEW_PAST_COUNT=1`, victory-shader `view_past.rs`; off by default,
//!   so the buffer stays at 0 and no line is written). The console's heap is plain memory, so such an index read whatever lay past
//!   it there: a stale or garbage index (rule 9), counted per shader so the shaders that compute one are
//!   named. Every lane that makes the handle counts, also lanes the console's EXEC would have left out:
//!   an upper bound.
//!
//! Both are read every `PAST_EVERY` presents on the present thread (live/present.rs), one line each.

use crate::{dev, VulkanBackend};
use ash::vk;

/// The per-shader table (victory-shader `FLAT_PAST_TABLE`, `FLAT_PAST_ENTRIES`; `tests::match_the_translator`):
/// from this byte, entries of four dwords by container id.
pub(crate) const TABLE: u32 = 64;
pub(crate) const ENTRIES: u32 = 1024;
/// Bytes of a count buffer.
const BYTES: u64 = TABLE as u64 + ENTRIES as u64 * 16;
/// Presents between two reports of a count (one line each, so the log stays small).
pub(crate) const PAST_EVERY: u64 = 150;

/// The two counts shaders keep: by address past the title window (`flatviews.rs`) and view indices
/// past the heap (the view clamp).
#[derive(Default)]
pub(crate) struct Past {
    pub(crate) flat: PastCount,
    pub(crate) view: PastCount,
}

/// One count buffer and what the last report read of it.
#[derive(Default)]
pub(crate) struct PastCount {
    pub(crate) buf: Option<dev::Buf>,
    seen: u32,
    /// Per table entry: its count at the last report.
    counts: Vec<u32>,
}

/// What a count did since the last report.
struct Since {
    new: u32,
    total: u32,
    recent: u64,
    /// The eight shaders with the most (first 8 hex digits of the shader-store key, how many, a recent
    /// value), and how many shaders had any.
    top: Vec<String>,
    shaders: usize,
}

impl PastCount {
    fn take(&mut self) -> Option<Since> {
        let p = self.buf.as_ref().map(|b| b.ptr as *const u32)?;
        // SAFETY: host-visible and coherent, BYTES long; the GPU writes it with atomics and plain stores
        // (a torn sample only mislabels one value).
        let rd = |i: usize| unsafe { std::ptr::read_volatile(p.add(i)) };
        let (n, lo, hi) = (rd(0), rd(1), rd(2));
        if n == self.seen {
            return None;
        }
        let new = n.wrapping_sub(self.seen);
        self.seen = n;
        self.counts.resize(ENTRIES as usize, 0);
        let mut per: Vec<(u32, u32, u64)> = vec![];
        for e in 0..ENTRIES as usize {
            let w = TABLE as usize / 4 + e * 4;
            let c = rd(w);
            let d = c.wrapping_sub(self.counts[e]);
            if d != 0 {
                self.counts[e] = c;
                per.push((d, rd(w + 1), u64::from(rd(w + 3)) << 32 | u64::from(rd(w + 2))));
            }
        }
        per.sort_by_key(|e| std::cmp::Reverse(e.0));
        let top = per
            .iter()
            .take(8)
            .map(|(d, id, a)| format!("{} +{d} ({a:#x})", id.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>()))
            .collect();
        Some(Since { new, total: n, recent: u64::from(hi) << 32 | u64::from(lo), top, shaders: per.len() })
    }
}

impl VulkanBackend {
    /// A zeroed count buffer with its descriptor written at the buffer family's slot `slot` (setup, before
    /// any GPU work names it). None, failed loudly, when it cannot be made: the shaders' counts then go
    /// to the slot's null descriptor and are lost.
    pub(crate) fn make_past_count(&mut self, slot: u32, what: &str) -> Option<dev::Buf> {
        match self.d.buffer_readback(BYTES, vk::BufferUsageFlags::STORAGE_BUFFER) {
            Ok(b) => {
                // SAFETY: host-visible and BYTES long; no GPU work names it yet.
                unsafe { std::ptr::write_bytes(b.ptr, 0, BYTES as usize) };
                let blob = self.buf_blob(crate::descjob::BufTy::Storage, b.addr, BYTES, vk::Format::UNDEFINED);
                self.queue_desc(1, slot, &blob);
                Some(b)
            }
            Err(e) => {
                self.fail("no count buffer: such shader accesses go uncounted", || format!("{what}: {e}"));
                None
            }
        }
    }

    /// The count of view indices past the heap (setup): its buffer at `layout::view_past_slot`.
    pub(crate) fn write_view_past(&mut self) {
        let slot = crate::layout::view_past_slot(self.cfg.heap_slots);
        self.past.view.buf = self.make_past_count(slot, "view indices past the heap");
    }

    /// Every `PAST_EVERY` presents (live/present.rs): the counts that moved since the last report, one
    /// line each, each a rule-32 error (`umem::loud`: logged, counted, an abort under VKB_STRICT=1).
    pub(crate) fn past_reports(&mut self, present: u64) -> Vec<String> {
        if !present.is_multiple_of(PAST_EVERY) {
            return vec![];
        }
        let mut lines = vec![];
        if let Some(s) = self.past.flat.take() {
            let line = format!(
                "vkback live: past the title window: {} accesses in the last {PAST_EVERY} presents ({} in all), a recent address {:#x}; by shader ({} with any): {}",
                s.new,
                s.total,
                s.recent,
                s.shaders,
                s.top.join(", ")
            );
            umem::loud::fail("title memory by address at or past the title window's end (shaders read 0, stores dropped)", || line.clone());
            lines.push(line);
        }
        if let Some(s) = self.past.view.take() {
            let line = format!(
                "vkback live: view indices past the heap: {} in the last {PAST_EVERY} presents ({} in all), a recent index {}; by shader ({} with any): {}",
                s.new,
                s.total,
                s.recent,
                s.shaders,
                s.top.join(", ")
            );
            umem::loud::fail("view index at or past the heap's end (read as the reserve slot's null; compute shaders counted)", || line.clone());
            lines.push(line);
        }
        lines
    }

    /// Teardown: both count buffers.
    pub(crate) fn free_past_counts(&mut self) {
        for b in [self.past.flat.buf.take(), self.past.view.buf.take()].into_iter().flatten() {
            self.d.free_buf(b);
        }
    }
}

#[cfg(test)]
mod tests {
    /// One layout, one set of facts (rule 3): the translator writes what is read here.
    #[test]
    fn match_the_translator() {
        use victory_shader::emit as e;
        assert_eq!(super::TABLE, e::FLAT_PAST_TABLE);
        assert_eq!(super::ENTRIES, e::FLAT_PAST_ENTRIES);
    }
}
