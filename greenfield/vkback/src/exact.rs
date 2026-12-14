//! Buffer views that do not start on 4 bytes: each gets a copy of its title bytes ("home") in one
//! persistent buffer, refreshed before the first op of each sync epoch that reads it.
//!
//! Why a copy: a console buffer descriptor's base is a byte address (RDNA V# `base_address`, 48
//! bits, no alignment), and the title puts 16-bit data at addresses ending in 2 (the world's mesh
//! shaders, e.g. f607be37, read a 16-bit value per 4 bytes from such a view through its raw twin).
//! The translator lowers those reads to dword loads from the view's base, so the base must be the
//! exact byte. A Vulkan storage-buffer descriptor cannot start there (minStorageBufferOffsetAlignment),
//! a copy of the bytes from that address on can. Learnings: d3d12-path-gaps.md (the D3D12 path nulls
//! such raw twins instead, `move_raw` fails on vkd3d-proton's descriptors).
//!
//! The descriptors of a slot point at its view's home from the slot write on and never move, so ops
//! recorded earlier into the same command buffer (direct descriptors are written at once) still
//! read the copy made right before them. A home goes back to the free list only once the timeline
//! passes the batch that may still read it.
use crate::fx::HashMap;
use std::collections::BTreeMap;

/// Which view a home stands for: the descriptors it gets, and whether what an op writes into it
/// goes back into title memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ExactKind {
    Shader,
    Unordered,
    Constant,
}

/// A view's title bytes: where they begin and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub addr: u64,
    pub len: u64,
    pub kind: ExactKind,
}

/// The size of each chunk the homes live in (fable-exact-buffer-point1-20261208): the homes used to live in one
/// 256 MB buffer made whole at first use, of which 8 runs held 288-491 KB at most (research/exact-buffer-vram).
/// A view whose home is larger gets a chunk of its own size. `VKB_EXACT_CHUNK_KB` (test only) makes it smaller, so
/// a run grows chunks (the forced-growth test).
pub(crate) const CHUNK: u64 = 16 << 20;
/// The most all chunks take together: the single buffer's size before the chunks. A home must fit in one chunk,
/// so the same total does not hold exactly the same homes as one buffer did (500 times past any run seen).
pub(crate) const CAP: u64 = 256 << 20;
/// The largest view that gets a home (the world's largest seen: a 288 KB index view).
pub(crate) const MOST: u64 = 64 << 20;
const _: () = assert!(2 * MOST <= CAP, "an unordered home of the largest view fits under the cap");

/// Where a view's home is: (chunk, offset in it); or a chunk of the given bytes must be added first; or none
/// (0 bytes, larger than `MOST`, or the chunks would pass `CAP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    At(usize, u64),
    NeedsChunk(u64),
    Refused,
}

impl Key {
    /// Bytes the copy takes in the descriptor (whole dwords).
    pub(crate) fn bytes(&self) -> u64 {
        self.len.next_multiple_of(4)
    }

    /// Bytes the home takes: the copy, for an unordered view also a snapshot of it beside it (what
    /// the op changed is written back, `exact_write_back`).
    pub(crate) fn span(&self) -> u64 {
        let one = self.bytes().next_multiple_of(256);
        if self.kind == ExactKind::Unordered { 2 * one } else { one }
    }
}

struct Home {
    chunk: usize,
    off: u64,
    refs: u32,
    due: bool,
    /// The sync epoch it was last copied in (`take_due`).
    copied: u64,
}

/// The homes, the slots that show them, and the ones read since the last op.
#[derive(Default)]
pub(crate) struct Homes {
    /// Each chunk's bytes and its own free ranges (one list per chunk: ranges of two chunks never join, so a home
    /// never straddles two buffers).
    chunks: Vec<(u64, BTreeMap<u64, u64>)>,
    /// The size of a new chunk (`CHUNK` unless set: `set_chunk`).
    chunk: Option<u64>,
    homes: HashMap<Key, Home>,
    slots: HashMap<u32, Key>,
    due: Vec<Key>,
    /// Homes let go: (serial the timeline must pass, chunk, offset, span).
    later: Vec<(u64, usize, u64, u64)>,
    /// Bytes of the homes held, of the homes let go and not free yet, and the most of the two together seen.
    live_bytes: u64,
    waiting_bytes: u64,
    high: u64,
    /// The serial a chunk could not be made at (`grow_failed`): no new try until a home is freed or 64 serials passed.
    failed_at: Option<u64>,
}

impl Homes {
    /// The size of a new chunk (test only: `VKB_EXACT_CHUNK_KB`).
    pub(crate) fn set_chunk(&mut self, bytes: u64) {
        self.chunk = Some(bytes.next_multiple_of(256).max(256));
    }

    /// A chunk of `bytes` was made: homes may live in it from now on. Its index.
    pub(crate) fn add_chunk(&mut self, bytes: u64) -> usize {
        self.chunks.push((bytes, BTreeMap::from([(0, bytes)])));
        self.failed_at = None;
        self.chunks.len() - 1
    }

    /// The size of a new chunk.
    pub(crate) fn chunk_bytes(&self) -> u64 {
        self.chunk.unwrap_or(CHUNK)
    }

    /// The bytes of the chunk a home of `key` needs when no chunk has room: a new chunk's size, or the home's.
    fn chunk_for(&self, key: Key) -> u64 {
        self.chunk_bytes().max(key.span())
    }

    /// Slot `index` shows `key` from now on: where its home is (`Place`). What the slot showed before is let go
    /// (`detach`). `NeedsChunk`: no chunk has room; the caller adds one (`add_chunk`) and asks again.
    pub(crate) fn attach(&mut self, index: u32, key: Key, serial: u64) -> Place {
        self.detach(index, serial);
        if let Some(h) = self.homes.get_mut(&key) {
            h.refs += 1;
            self.slots.insert(index, key);
            return Place::At(h.chunk, h.off);
        }
        if key.len == 0 || key.len > MOST {
            return Place::Refused;
        }
        let span = key.span();
        // First fit, lowest chunk first (the first chunk is taken again once homes there are freed).
        let found = self.chunks.iter_mut().enumerate().find_map(|(c, (_, free))| crate::arena::take(free, span, 256).map(|off| (c, off)));
        let Some((chunk, off)) = found else {
            let bytes = self.chunk_for(key);
            let total: u64 = self.chunks.iter().map(|c| c.0).sum();
            return if total + bytes > CAP { Place::Refused } else { Place::NeedsChunk(bytes) };
        };
        self.homes.insert(key, Home { chunk, off, refs: 1, due: false, copied: u64::MAX });
        self.slots.insert(index, key);
        self.live_bytes += span;
        self.high = self.high.max(self.live_bytes + self.waiting_bytes);
        Place::At(chunk, off)
    }

    /// Whether a new chunk may be tried at serial `serial`: not within 64 serials of a failed try, unless a home was
    /// freed since (`retire`), so a failing `vkAllocateMemory` is not repeated for every view.
    pub(crate) fn may_grow(&self, serial: u64) -> bool {
        self.failed_at.is_none_or(|f| serial >= f + 64)
    }

    /// A chunk could not be made (or not handed out) at serial `serial`.
    pub(crate) fn grow_failed(&mut self, serial: u64) {
        self.failed_at = Some(serial);
    }

    /// Slot `index` shows no home any more; a home no slot shows goes back once the timeline passes
    /// `serial` (the batch that may still read it).
    pub(crate) fn detach(&mut self, index: u32, serial: u64) {
        let Some(key) = self.slots.remove(&index) else { return };
        let Some(h) = self.homes.get_mut(&key) else { return };
        h.refs -= 1;
        if h.refs == 0 {
            let (chunk, off) = (h.chunk, h.off);
            self.homes.remove(&key);
            self.due.retain(|k| *k != key);
            self.later.push((serial, chunk, off, key.span()));
            self.live_bytes -= key.span();
            self.waiting_bytes += key.span();
        }
    }

    /// Slot `index` is read by the op being recorded: its home is copied before that op.
    pub(crate) fn read(&mut self, index: u32) {
        let Some(key) = self.slots.get(&index) else { return };
        if let Some(h) = self.homes.get_mut(key)
            && !h.due
        {
            h.due = true;
            self.due.push(*key);
        }
    }

    /// The view slot `index` shows a home of, and the home's chunk and offset.
    pub(crate) fn home_of(&self, index: u32) -> Option<(Key, usize, u64)> {
        let key = self.slots.get(&index)?;
        let h = self.homes.get(key)?;
        Some((*key, h.chunk, h.off))
    }

    pub(crate) fn any_due(&self) -> bool {
        !self.due.is_empty()
    }

    /// The homes read since the last call that were not copied in sync epoch `epoch` yet, with
    /// their chunks and offsets; they count as copied in it from now on. Within an epoch (no barrier between
    /// two ops) an op is not promised what an earlier one wrote (D3D12's and the console's
    /// contract: a UAV barrier orders them), so one copy per epoch reads what the op may rely on.
    pub(crate) fn take_due(&mut self, epoch: u64) -> Vec<(Key, usize, u64)> {
        let due = std::mem::take(&mut self.due);
        due.into_iter()
            .filter_map(|k| {
                let h = self.homes.get_mut(&k)?;
                h.due = false;
                if h.copied == epoch {
                    return None;
                }
                h.copied = epoch;
                Some((k, h.chunk, h.off))
            })
            .collect()
    }

    /// A list starts: every home is copied again at its next read. The title may have written the
    /// bytes from the CPU between lists without a barrier the epochs see (the D3D12 path refreshes
    /// its copies per list, shadow.rs:5875-5877).
    pub(crate) fn stale_all(&mut self) {
        for h in self.homes.values_mut() {
            h.copied = u64::MAX;
        }
    }

    /// The timeline passed `done`: homes let go before it are free again.
    pub(crate) fn retire(&mut self, done: u64) {
        if !self.later.iter().any(|l| l.0 <= done) {
            return;
        }
        // In place, so `later` keeps its capacity (as `VulkanBackend::retire`'s list).
        let passed: Vec<_> = self.later.extract_if(.., |l| l.0 <= done).collect();
        for (_, chunk, off, span) in passed {
            if let Some((_, free)) = self.chunks.get_mut(chunk) {
                crate::arena::give(free, off, span);
            }
            self.waiting_bytes -= span;
        }
        // Room came back: a chunk that could not be made may be tried again.
        self.failed_at = None;
    }

    /// The serials the homes let go wait for (`retire::move_list_tags` moves them with the open lists).
    pub(crate) fn later_tags(&mut self) -> impl Iterator<Item = &mut u64> {
        self.later.iter_mut().map(|l| &mut l.0)
    }

    /// The serials of the homes `retire(done)` frees.
    pub(crate) fn passed(&self, done: u64) -> impl Iterator<Item = u64> + '_ {
        self.later.iter().map(|l| l.0).filter(move |&s| s <= done)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Homes held and their bytes (diagnostics).
    pub(crate) fn usage(&self) -> (usize, u64) {
        (self.homes.len(), self.live_bytes)
    }

    /// Chunks and their bytes, the bytes of homes let go and not free yet, and the most bytes held and waiting
    /// together so far (diagnostics: the headroom of the first chunk).
    pub(crate) fn chunk_usage(&self) -> (usize, u64, u64, u64) {
        (self.chunks.len(), self.chunks.iter().map(|c| c.0).sum(), self.waiting_bytes, self.high)
    }
}

use crate::VulkanBackend;
use ash::vk;

/// The usage of an exact-copy chunk.
fn chunk_usage() -> vk::BufferUsageFlags {
    vk::BufferUsageFlags::STORAGE_BUFFER
        | vk::BufferUsageFlags::UNIFORM_BUFFER
        | vk::BufferUsageFlags::UNIFORM_TEXEL_BUFFER
        | vk::BufferUsageFlags::STORAGE_TEXEL_BUFFER
        | vk::BufferUsageFlags::TRANSFER_DST
        | vk::BufferUsageFlags::TRANSFER_SRC
}

impl VulkanBackend {
    /// The first exact-copy chunk, made at backend start (`setup_root_buffers`), where no batch is in flight: a slot
    /// may name it at once. Before the chunks the one buffer was made at first use and named by the same slot write,
    /// while batches sent before it could still read slots in place (the fresh-memory rule, devlost-3 H1;
    /// fable-exact-buffer-point1-20261208 change 1). `VKB_EXACT_CHUNK_KB`: test only, smaller chunks (forced growth).
    pub(crate) fn exact_first_chunk(&mut self) -> Result<(), String> {
        static KB: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        if let Some(kb) = *KB.get_or_init(|| crate::envc!("VKB_EXACT_CHUNK_KB").ok().and_then(|v| v.parse::<u64>().ok()).filter(|&k| k > 0)) {
            self.exact.set_chunk(kb << 10);
        }
        let bytes = self.exact.chunk_bytes();
        let b = self.d.buffer(bytes, chunk_usage(), false)?;
        self.exact_buf.push(b);
        self.exact.add_chunk(bytes);
        Ok(())
    }

    /// One more exact-copy chunk of `bytes`, handed out only once the GPU passed a submission made after its
    /// allocation (live; as `own_memory`): a slot written in place names it right after, and a batch sent before could
    /// reach it while its page tables are not written yet (devlost-3 H1). Not tried again within 64 serials of a
    /// failure unless a home was freed (`Homes::may_grow`). False: no chunk (noted).
    fn exact_grow(&mut self, bytes: u64) -> bool {
        if !self.exact.may_grow(self.serial) {
            self.fail("buffer view not on 4 bytes: no chunk for copies, not tried again yet (null)", || format!("{} KB", bytes >> 10));
            return false;
        }
        let t0 = crate::tick::Tick::now();
        let b = match self.d.buffer(bytes, chunk_usage(), false) {
            Ok(b) => b,
            Err(e) => {
                self.exact.grow_failed(self.serial);
                self.fail("buffer view not on 4 bytes: no chunk for copies (null)", || e);
                return false;
            }
        };
        self.pf("exact: of which a new chunk for copies (vkAllocateMemory)", t0);
        if self.live {
            let s = self.serial + 1;
            if !self.wait_fresh(s, "exact-copy chunk waited for (GPU past a submission made after its allocation)") {
                // SAFETY: the buffer was made above; no descriptor names it and no command uses it yet.
                unsafe {
                    self.d.dev.destroy_buffer(b.buf, None);
                    self.d.dev.free_memory(b.mem, None);
                }
                self.exact.grow_failed(self.serial);
                if !self.lost {
                    self.fail("exact-copy chunk not handed out: the wait for a submission after its allocation failed (null)", || format!("serial {s}, {} KB", bytes >> 10));
                }
                return false;
            }
        }
        self.exact_buf.push(b);
        let n = self.exact.add_chunk(bytes);
        self.note("exact-copy chunk added", || format!("chunk {n}, {} KB", bytes >> 10));
        true
    }

    /// Slot `index` shows a buffer view that does not start on 4 bytes (`write_buffer`; the caller
    /// nulled the slot first): its descriptors, and its raw twin's, point at the view's home, which
    /// is copied before the next op (`exact_copy_due`). An unordered view's home is written back
    /// after each op (`exact_write_back`). Over no title memory, too large or without room: null.
    pub(crate) fn exact_view(&mut self, index: u32, key: Key) {
        if key.len == 0 {
            // A view of 0 bytes: every access is out of range on the console (reads 0), as the null descriptor.
            self.note("buffer view of 0 bytes (null)", || format!("{:#x} {:?} view, slot {index}", key.addr, key.kind));
            return;
        }
        if self.tm.as_ref().and_then(|t| t.locate(key.addr)).is_none() {
            // Stale words (0x9, 0xd00000007 ...): no title memory there.
            if key.addr < 0x10000 {
                // The null page (never mapped, here or on the console): the title's own null or stale
                // view (a null base plus a first element, 0x7 / 0x9; constant and shader views alike,
                // loud-fail n4 2026-11-29). The D3D12 path finds no copy there and nulls it too
                // (linux/avatarmanz victory-gpu descriptor/host.rs `View::Constant` shadow::find ->
                // None): a note (rule 5), not a rule-32 error.
                self.note("buffer view in the null page (null)", || format!("{:#x} len {} {:?} view, slot {index}", key.addr, key.len, key.kind));
            } else {
                let tl = umem::timeline::hole("buffer view not on 4 bytes over no title memory", key.addr);
                self.fail("buffer view not on 4 bytes over no title memory (null)", || format!("{:#x} len {} {:?} view, slot {index} {tl}", key.addr, key.len, key.kind));
            }
            return;
        }
        // At most one chunk is added: a new chunk is at least the home's size, so the second ask places it.
        let mut place = self.exact.attach(index, key, self.serial + 1);
        if let Place::NeedsChunk(bytes) = place {
            if !self.exact_grow(bytes) {
                return;
            }
            // After the wait, with the serial current then.
            place = self.exact.attach(index, key, self.serial + 1);
        }
        let Place::At(chunk, off) = place else {
            self.fail("buffer view not on 4 bytes without room for a copy (null)", || format!("{:#x} len {}", key.addr, key.len));
            return;
        };
        let Some(at) = self.exact_buf.get(chunk).map(|b| b.addr + off) else {
            self.fail("buffer view not on 4 bytes: home in a chunk that is not there (null)", || format!("chunk {chunk}"));
            return;
        };
        self.note(
            match key.kind {
                ExactKind::Shader => "buffer view not on 4 bytes (own copy, shader view)",
                ExactKind::Unordered => "buffer view not on 4 bytes (own copy, unordered: copied back)",
                ExactKind::Constant => "buffer view not on 4 bytes (own copy, constants)",
            },
            || format!("{:#x} len {}", key.addr, key.len),
        );
        // The buffer family's one array: the storage form at the slot and its raw twin's
        // (`write_buffer`, `write_twin`); one storage descriptor serves every access kind of the
        // family (`vk-mutprobe`'s payload matrix).
        for i in [index, index + crate::RAW_TWIN] {
            let blob = self.buf_blob(crate::descjob::BufTy::Storage, at, key.bytes(), vk::Format::UNDEFINED);
            self.queue_desc(1, i, &blob);
        }
        self.exact.read(index);
    }

    /// A typed view of slot `index` that shows a home (`exact_view`): its texel buffer descriptor,
    /// on the home as well.
    pub(crate) fn exact_texel(&mut self, index: u32, srv: bool, format: u32) {
        let Some((key, chunk, off)) = self.exact.home_of(index) else { return };
        let Some((vf, _)) = crate::fmt::dxgi(format, false) else { return };
        let Some(at) = self.exact_buf.get(chunk).map(|b| b.addr + off) else { return };
        let ty = if srv { crate::descjob::BufTy::UniformTexel } else { crate::descjob::BufTy::StorageTexel };
        let blob = self.buf_blob(ty, at, key.len, vf);
        self.queue_desc(1, index, &blob);
    }

    /// Before an op (`pre_op`): the homes of the slots read for it are copied from title memory,
    /// after everything recorded before, unless copied in this sync epoch already (an earlier op of
    /// the same list may write those bytes behind a barrier: vk24, copied once per command buffer,
    /// every vertex of mesh b7a81f5b read index 0). vk31, once per op: 101,279 copies of
    /// 288 KB in about three world minutes.
    pub(crate) fn exact_copy_due(&mut self, cb: vk::CommandBuffer) {
        if !self.exact.any_due() {
            return;
        }
        // Precise sync: one copy per epoch (`Homes::take_due`); otherwise every op is its own.
        let epoch = if self.precise { self.sync_stats.epochs } else { u64::MAX - 1 - (self.draws + self.dispatches) };
        let due = self.exact.take_due(epoch);
        if due.is_empty() {
            return;
        }
        self.end_pass(cb);
        self.barrier_all(cb);
        for (key, chunk, off) in due {
            // Each home's own chunk: its buffer for the copies, its address for the write-back.
            let Some((dst, base)) = self.exact_buf.get(chunk).map(|b| (b.buf, b.addr)) else { continue };
            let Some(loc) = self.tm.as_ref().and_then(|t| t.locate_span(key.addr, key.len)) else {
                let tl = umem::timeline::hole("buffer view not on 4 bytes: title memory gone before its copy", key.addr);
                self.fail("buffer view not on 4 bytes: title memory gone before its copy (stale copy read)", || format!("{:#x} {tl}", key.addr));
                continue;
            };
            let len = key.len.min(loc.remaining);
            let snap = key.span() / 2;
            if len < key.bytes() {
                // The view runs past its backing block (or ends off 4 bytes): the bytes after the
                // copy read 0, as reads past a view's end on the D3D12 path (pipeline/host.rs
                // robustness), not a previous home's bytes.
                if len < key.len {
                    let tl = umem::timeline::hole("buffer view not on 4 bytes past its title memory", key.addr + len);
                    self.fail("buffer view not on 4 bytes past its title memory (tail reads 0)", || format!("{:#x} len {} of {} {tl}", key.addr, len, key.len));
                }
                // Only the tail from the dword the copy ends in; the copy below (after a barrier)
                // writes that dword's leading bytes again.
                let from = len & !3;
                unsafe {
                    self.vk.cmd_fill_buffer(cb, dst, off + from, key.bytes() - from, 0);
                    if key.kind == ExactKind::Unordered {
                        self.vk.cmd_fill_buffer(cb, dst, off + snap + from, key.bytes() - from, 0);
                    }
                }
                self.barrier_all(cb);
            }
            unsafe {
                self.vk.cmd_copy_buffer(cb, loc.buffer, dst, &[vk::BufferCopy { src_offset: loc.offset, dst_offset: off, size: len }]);
                if key.kind == ExactKind::Unordered {
                    self.vk.cmd_copy_buffer(cb, loc.buffer, dst, &[vk::BufferCopy { src_offset: loc.offset, dst_offset: off + snap, size: len }]);
                }
            }
            if key.kind == ExactKind::Unordered {
                self.exact_back.push((base + off, base + off + snap, loc.device_address, len));
            }
            self.exact_copies += 1;
        }
        self.barrier_all(cb);
    }

    /// After an op (`sync_op`): what it wrote into homes of unordered views goes back into title
    /// memory, byte by byte where the copy differs from its snapshot (shaders/writeback.comp): the
    /// console writes those bytes in place. shortcut: a byte the op wrote with the value it already
    /// had is not written back (the same as a write that did not happen, unless another view wrote
    /// that byte in between).
    pub(crate) fn exact_write_back(&mut self) {
        if self.exact_back.is_empty() {
            return;
        }
        let Some(cb) = self.cb else { return };
        let todo = std::mem::take(&mut self.exact_back);
        self.end_pass(cb);
        self.barrier_all(cb);
        // The bind cache does not know about this compute pipeline (as for rect lists).
        self.bound.1[1] = vk::Pipeline::null();
        self.bound.2[1] = vk::PipelineLayout::null();
        unsafe { self.vk.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.writeback.0) };
        for (copy, snap, title, len) in todo {
            let mut pc = [0u8; 28];
            pc[..8].copy_from_slice(&copy.to_le_bytes());
            pc[8..16].copy_from_slice(&snap.to_le_bytes());
            pc[16..24].copy_from_slice(&title.to_le_bytes());
            pc[24..28].copy_from_slice(&(len as u32).to_le_bytes());
            unsafe {
                self.vk.cmd_push_constants(cb, self.writeback.1, vk::ShaderStageFlags::COMPUTE, 0, &pc);
                self.vk.cmd_dispatch(cb, len.div_ceil(64).clamp(1, 65_535) as u32, 1, 1);
            }
            self.exact_backs += 1;
        }
        self.barrier_all(cb);
        self.need_barrier = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1 << 10;
    const MB: u64 = 1 << 20;

    fn key(addr: u64, len: u64) -> Key {
        Key { addr, len, kind: ExactKind::Shader }
    }

    /// Homes with a first chunk of `chunk` bytes, as the backend makes at start.
    fn homes(chunk: u64) -> Homes {
        let mut h = Homes::default();
        h.set_chunk(chunk);
        h.add_chunk(h.chunk_bytes());
        h
    }

    /// `attach`, adding the chunk asked for (as `exact_view` does after its wait).
    fn place(h: &mut Homes, index: u32, k: Key, serial: u64) -> Place {
        match h.attach(index, k, serial) {
            Place::NeedsChunk(bytes) => {
                h.add_chunk(bytes);
                h.attach(index, k, serial)
            }
            p => p,
        }
    }

    #[test]
    fn slots_of_one_view_share_its_home_and_it_moves_never() {
        let mut h = homes(CHUNK);
        let a = h.attach(1, key(0x14fd1dd2, 294_914), 1);
        assert!(matches!(a, Place::At(0, _)));
        assert_eq!(h.attach(2, key(0x14fd1dd2, 294_914), 1), a);
        let b = h.attach(3, key(0x1002, 6), 1);
        assert_ne!(a, b);
        let Place::At(_, off) = b else { panic!("{b:?}") };
        assert_eq!(off % 256, 0);
        // Slot 1 lets go; slot 2 still shows it.
        h.detach(1, 5);
        h.retire(10);
        assert_eq!(h.attach(4, key(0x14fd1dd2, 294_914), 10), a);
    }

    /// The cap holds as a sum of chunks, and a home let go waits for the timeline (was: one 256 MB buffer full).
    #[test]
    fn a_home_let_go_waits_for_the_timeline_and_the_cap_is_a_sum() {
        let mut h = homes(CHUNK);
        // Each view of MOST gets a chunk of its own size: 16 + 3 x 64 MB, the fourth would pass the cap.
        let a = place(&mut h, 1, key(0x2, MOST), 1);
        assert_eq!(a, Place::At(1, 0));
        assert_eq!(place(&mut h, 2, key(0x6, MOST), 1), Place::At(2, 0));
        assert_eq!(place(&mut h, 3, key(0xa, MOST), 1), Place::At(3, 0));
        assert_eq!(h.chunk_usage().1, CHUNK + 3 * MOST);
        assert_eq!(h.attach(4, key(0xe, MOST), 1), Place::Refused, "past the cap");
        // Slot 1 shows another view; its old home waits for serial 7.
        assert_eq!(h.attach(1, key(0x12, MOST), 7), Place::Refused);
        h.retire(6);
        assert_eq!(h.attach(5, key(0x16, MOST), 6), Place::Refused);
        h.retire(7);
        assert_eq!(h.attach(5, key(0x16, MOST), 7), a);
    }

    /// Free ranges of two chunks never join: a home lands whole in one chunk, lowest chunk first, and the first chunk
    /// is taken again once a home there is freed.
    #[test]
    fn a_home_never_straddles_chunks_and_the_lowest_chunk_comes_first() {
        let mut h = homes(512 * KB);
        assert_eq!(place(&mut h, 1, key(0x1002, 256 * KB), 1), Place::At(0, 0));
        // Full for this size: a second chunk.
        assert_eq!(h.attach(2, key(0x2002, 384 * KB), 1), Place::NeedsChunk(512 * KB));
        h.add_chunk(512 * KB);
        assert_eq!(h.attach(2, key(0x2002, 384 * KB), 1), Place::At(1, 0));
        // Chunk 1 empty again; chunk 0's free tail (256 KB) and chunk 1 must not form one 768 KB range.
        h.detach(2, 2);
        h.retire(2);
        assert_eq!(h.attach(3, key(0x3002, 384 * KB), 2), Place::At(1, 0), "not at chunk 0 offset 256 KB");
        // Chunk 0 has room again for a small home: it comes first.
        h.detach(1, 3);
        h.retire(3);
        assert_eq!(h.attach(4, key(0x4002, 6), 3), Place::At(0, 0));
    }

    /// A view larger than a chunk and up to MOST gets a chunk of its own size; an unordered one holds its snapshot too.
    #[test]
    fn a_large_view_gets_a_chunk_of_its_own_size() {
        let mut h = homes(CHUNK);
        assert_eq!(h.attach(1, key(0x2, 20 * MB), 1), Place::NeedsChunk(20 * MB));
        let u = Key { addr: 0x6, len: 20 * MB, kind: ExactKind::Unordered };
        assert_eq!(h.attach(2, u, 1), Place::NeedsChunk(40 * MB));
        assert_eq!(h.attach(3, key(0xa, MOST + 1), 1), Place::Refused);
    }

    #[test]
    fn reads_are_copied_once_per_op_and_not_after_the_slot_lets_go() {
        let mut h = homes(CHUNK);
        let Place::At(c, a) = h.attach(1, key(0x2, 100), 1) else { panic!() };
        let _ = h.attach(2, key(0x2, 100), 1);
        h.read(1);
        h.read(2);
        h.read(9);
        assert_eq!(h.take_due(7), vec![(key(0x2, 100), c, a)]);
        assert!(!h.any_due());
        // Read again in the same epoch: no second copy; in the next one: copied.
        h.read(1);
        assert!(h.take_due(7).is_empty());
        h.read(2);
        assert_eq!(h.take_due(8), vec![(key(0x2, 100), c, a)]);
        h.read(1);
        h.detach(1, 2);
        h.detach(2, 2);
        assert!(h.take_due(9).is_empty());
        assert!(h.is_empty());
    }

    /// `take_due` and `home_of` name the home's own chunk.
    #[test]
    fn due_homes_name_their_chunk() {
        let mut h = homes(512 * KB);
        assert_eq!(place(&mut h, 1, key(0x1002, 300 * KB), 1), Place::At(0, 0));
        assert_eq!(place(&mut h, 2, key(0x2002, 300 * KB), 1), Place::At(1, 0));
        assert_eq!(h.home_of(2), Some((key(0x2002, 300 * KB), 1, 0)));
        h.read(2);
        assert_eq!(h.take_due(1), vec![(key(0x2002, 300 * KB), 1, 0)]);
    }

    #[test]
    fn an_unordered_home_holds_a_snapshot_too() {
        let k = Key { addr: 0x2, len: 300, kind: ExactKind::Unordered };
        assert_eq!(k.bytes(), 300);
        assert_eq!(k.span(), 1024);
        assert_eq!(key(0x2, 301).bytes(), 304);
        assert_eq!(key(0x2, 0).span(), 0);
    }

    #[test]
    fn empty_and_too_large_views_get_no_home() {
        let mut h = homes(CHUNK);
        assert_eq!(h.attach(1, key(0x2, 0), 1), Place::Refused);
        assert_eq!(h.attach(1, key(0x2, MOST + 1), 1), Place::Refused);
        assert!(h.is_empty());
    }

    /// Bytes held, let go and waiting, and the most of both together (the memory line's headroom figures).
    #[test]
    fn occupancy_counts_homes_waiting_for_the_timeline() {
        let mut h = homes(CHUNK);
        let _ = h.attach(1, key(0x1002, 1000), 1);
        let _ = h.attach(2, key(0x2002, 1000), 1);
        assert_eq!(h.usage(), (2, 2048));
        h.detach(1, 5);
        assert_eq!(h.usage(), (1, 1024));
        assert_eq!(h.chunk_usage(), (1, CHUNK, 1024, 2048));
        let _ = h.attach(3, key(0x3002, 1000), 5);
        assert_eq!(h.chunk_usage().3, 3072, "held and waiting together");
        h.retire(5);
        assert_eq!(h.chunk_usage(), (1, CHUNK, 0, 3072));
    }

    /// A failed chunk is not tried again for 64 serials, unless a home was freed since.
    #[test]
    fn a_failed_chunk_waits_before_it_is_tried_again() {
        let mut h = homes(CHUNK);
        assert!(h.may_grow(10));
        h.grow_failed(10);
        assert!(!h.may_grow(73));
        assert!(h.may_grow(74));
        let _ = h.attach(1, key(0x1002, 6), 10);
        h.detach(1, 11);
        assert!(!h.may_grow(20));
        h.retire(11);
        assert!(h.may_grow(20), "a home was freed");
    }

    /// A setup flush while lists are open moves the tags of homes let go to the lists' serial
    /// (`retire::move_list_tags`): `passed` names what `retire` frees, by the moved tags.
    #[test]
    fn homes_let_go_follow_a_moved_tag() {
        let mut h = homes(CHUNK);
        let _ = h.attach(1, key(0x1002, 6), 1);
        let _ = h.attach(2, key(0x2002, 6), 1);
        let _ = h.attach(3, key(0x3002, 6), 1);
        // Two homes let go by the open lists (serial 10, tag 11), one before them (tag 10).
        h.detach(1, 11);
        h.detach(2, 11);
        h.detach(3, 10);
        assert_eq!(crate::retire::move_tag(h.later_tags(), 11, 12), 2);
        // The setup batch at 11 is done: only the older home goes.
        assert_eq!(h.passed(11).collect::<Vec<_>>(), vec![10]);
        h.retire(11);
        assert_eq!(h.passed(11).count(), 0);
        assert_eq!(h.passed(12).collect::<Vec<_>>(), vec![12, 12]);
        h.retire(12);
        assert_eq!(h.passed(u64::MAX).count(), 0);
    }
}
