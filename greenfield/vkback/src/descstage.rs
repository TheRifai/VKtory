//! GPU-ordered descriptor bytes (Goal H, staged descriptor copies "b''": plans/staged-copies.md in
//! the capture notes, Fable's point-1 ruling of 2026-12-04).
//!
//! A slot of an image made while batches sent before it may still run (`hold_new`'s case) is not
//! written by the CPU. Its bytes go into the open setup command buffer instead, as
//! vkCmdUpdateBuffer after the setup's fills, followed by a descriptor-buffer barrier
//! (`VulkanBackend::stage_emit`, in `take_setup`). Every setup buffer opens with a full barrier
//! (`record_setup`) and goes at the head of the next submission, so the GPU writes the slot only
//! after every earlier batch on the one queue has finished, and after the image's layout change,
//! clear and fill. Older batches keep reading the old bytes to their end; the batch that asked for
//! the image reads it filled. Nothing here depends on knowing which batch reads which slot, which
//! is what broke the CPU write of hold-direct (reads picked by index in a shader are not seen).
//!
//! The submission that takes the setup buffer is the records' *carrier*: serial `serial + 1` when
//! staged (`submit` and `flush_setup` take the setup before every bump of the serial). Until the
//! timeline passes the carrier the slot is *pending*: every later write of any of its positions
//! (both bindings, the raw twin, the stride table's two entries) is staged behind the first one
//! (the guard), so an older GPU copy can never land on a newer CPU write. The guard sits where
//! the bytes enter: `queue_write_raw` (the sink of `queue_desc`, `queue_write` and the jobs run on
//! the renderer), `collect_null` and `run_job` (a job of a pending slot runs now, its bytes come
//! back through the sink instead of going to the helper). The pending bit is bit 3 of the slot's
//! `SlotMasks` word, a cache of `Stage::pending`.
//!
//! What the old bytes name stays alive for the batches before the carrier: whatever `slot_reset`
//! lets go is tagged `serial + 1` = the carrier, moved with the lists' tags by a setup flush while
//! lists are open (retire.rs); a flush with no lists open between the reset and the staging is
//! caught at the staging and its tags raised to the carrier (`raise_to`).
//!
//! `VKB_DESC_ORDERED` (`mode`): 1 (the default) stages; 0 holds as before and counts what 1 would stage.
//!
//! Counterparts: victory-gpu `show_new_later` (descriptor/host.rs) holds a new image's slot null,
//! as `hold_new` does in mode 0; vkd3d-proton has none (the application keeps a descriptor's
//! resource resident and unchanged while work that reads it runs). Writing descriptor bytes on the
//! GPU timeline is vkback's own, for the title's heap written in place while earlier work runs.

use crate::*;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// The most bytes one vkCmdUpdateBuffer takes (VUID-vkCmdUpdateBuffer-dataSize-00037).
pub const MAX_UPDATE: usize = 65536;

/// `VKB_DESC_ORDERED` (ab, default 1): `1` (and unset) stages a new image's slot bytes into the setup
/// buffer (this module); `0` is the old path, which holds the slot null until the batches sent before it
/// ran (`hold_new`) and counts what mode 1 would stage. Read here only, once; any other value stops the
/// start (`Live::new` reads it first, `stage_init`). The backend keeps it in `Stage::mode`.
/// Owner: Goal H (staged descriptor copies b''). Reason: a held slot shows nothing for a frame or more
/// (the one-frame pop, docs/TASKS.md "Newly made images show empty for a frame"). Removal: mode 0 is kept
/// for one cycle; the next change removes it and `hold_new`'s hold path (rule 23).
pub(crate) fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_mode(crate::envc!("VKB_DESC_ORDERED").ok()).unwrap_or_else(|e| panic!("{e}")))
}

/// The switch's value: unset is 1; `0` or `1` exactly; anything else is an error.
pub(crate) fn parse_mode(v: Option<&str>) -> Result<u8, String> {
    match v {
        None | Some("1") => Ok(1),
        Some("0") => Ok(0),
        Some(v) => Err(format!("VKB_DESC_ORDERED={v:?}: must be 0 or 1")),
    }
}

/// Whether a hold case can be staged: a slot of the primary heap (`heap`, the range `slot_index`
/// maps first) below `RAW_TWIN` (only those have a pending bit), recorded live with direct
/// descriptors and batched submission. Otherwise it holds as before (ruling changes 2 and 4).
pub(crate) fn stageable(addr: u64, heap: (u64, u64), index: u32, live_direct_batched: bool) -> bool {
    live_direct_batched && addr >= heap.0 && addr < heap.1 && index < RAW_TWIN
}

/// The guard's decision on bytes written at `off` of buffer `sel`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Guard {
    /// Written as usual.
    Pass,
    /// Staged behind the pending slot's copy.
    Stage(u32),
    /// The offset maps to no slot (reported loudly; written as usual).
    NoSlot,
}

/// The guard (mode 1, some slot pending): bytes of a pending slot go behind its staged copy.
/// Samplers (`sel` 1) are never staged.
pub(crate) fn guard(mode: u8, masks: &crate::descjob::SlotMasks, g: &Geo, sel: u8, off: u64) -> Guard {
    if mode != 1 || sel == 1 {
        return Guard::Pass;
    }
    match slot_of(g, sel, off) {
        None => Guard::NoSlot,
        Some(s) if masks.pending(s) => Guard::Stage(s),
        Some(_) => Guard::Pass,
    }
}

/// Where a fresh image's memory came from (`Arena::made`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Arena,
    OwnMemory,
    LinearInPlace,
}

/// What made a slot pending.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Case {
    /// `hold_new`'s case: a slot of an image made while batches sent before it may run.
    Hold,
    /// A later write of a slot whose staged copy the GPU has not run.
    Guard,
}

/// What the hold site does with a slot write.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Route {
    /// Written by the CPU now (the image is not fresh, or the GPU passed the batches before it).
    Write,
    /// Null until the GPU passed the batches before the image (`hold_new`, today's path).
    Hold,
    /// Its bytes go into the setup buffer (mode 1).
    Stage,
}

/// The route of a slot write: `fresh_unpassed`, the image was made while batches the GPU has not
/// passed may run; `stageable`, the slot can be staged (live, direct, batched, a primary-heap slot
/// below `RAW_TWIN`). Mode 0 never stages.
pub(crate) fn route(mode: u8, fresh_unpassed: bool, stageable: bool) -> Route {
    if !fresh_unpassed {
        Route::Write
    } else if mode == 1 && stageable {
        Route::Stage
    } else {
        Route::Hold
    }
}

/// One staged write: `len` bytes at `off` of buffer `sel` (0 resources, 2 stride table).
#[derive(Clone, Copy)]
pub struct Rec {
    pub sel: u8,
    pub len: u8,
    pub off: u64,
    pub data: [u8; DESC_MAX],
}

impl Rec {
    /// A record of `bytes` (non-empty, at most `DESC_MAX`, offset and length multiples of 4: the
    /// rule of vkCmdUpdateBuffer, VUID-vkCmdUpdateBuffer-dstOffset-00036 and -dataSize-00038).
    pub fn new(sel: u8, off: u64, bytes: &[u8]) -> Result<Rec, String> {
        if bytes.is_empty() || bytes.len() > DESC_MAX || !bytes.len().is_multiple_of(4) || !off.is_multiple_of(4) {
            return Err(format!("buffer {sel} +{off:#x} len {}", bytes.len()));
        }
        let mut data = [0u8; DESC_MAX];
        data[..bytes.len()].copy_from_slice(bytes);
        Ok(Rec { sel, len: bytes.len() as u8, off, data })
    }

    fn bytes(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }
}

/// One vkCmdUpdateBuffer: `bytes` at `off` of buffer `sel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub sel: u8,
    pub off: u64,
    pub bytes: Vec<u8>,
}

/// Appends `bytes` at `off` of `sel`: onto the last run when it ends there and stays within
/// `MAX_UPDATE`, else as a run of its own.
fn append(runs: &mut Vec<Run>, sel: u8, off: u64, bytes: &[u8]) {
    if let Some(r) = runs.last_mut()
        && r.sel == sel
        && r.off + r.bytes.len() as u64 == off
        && r.bytes.len() + bytes.len() <= MAX_UPDATE
    {
        r.bytes.extend_from_slice(bytes);
        return;
    }
    runs.push(Run { sel, off, bytes: bytes.to_vec() });
}

/// The records as disjoint runs per buffer, the last record winning where records overlap, each
/// run at most `MAX_UPDATE` bytes. Two vkCmdUpdateBuffer of the same bytes in one command buffer
/// without a barrier between them are a write-after-write hazard (their order is not the
/// recording order), so the merge happens here, on the CPU (Neon's change 1; as `sync.rs`
/// `disjoint_staged_regions` does for the staged copies of non-direct descriptors).
pub fn merge(recs: &[Rec]) -> Vec<Run> {
    let mut order: Vec<usize> = (0..recs.len()).collect();
    order.sort_by_key(|&i| (recs[i].sel, recs[i].off, i));
    let overlap = order.windows(2).any(|w| {
        let (a, b) = (&recs[w[0]], &recs[w[1]]);
        a.sel == b.sel && a.off + u64::from(a.len) > b.off
    });
    let mut runs = Vec::new();
    if !overlap {
        for i in order {
            append(&mut runs, recs[i].sel, recs[i].off, recs[i].bytes());
        }
        return runs;
    }
    // A slot written twice in one carrier (rare): by 4-byte word, the last record's word kept.
    let mut words: BTreeMap<(u8, u64), [u8; 4]> = BTreeMap::new();
    for r in recs {
        for (k, w) in r.bytes().chunks_exact(4).enumerate() {
            words.insert((r.sel, r.off + 4 * k as u64), w.try_into().expect("chunks of 4"));
        }
    }
    for ((sel, off), w) in words {
        append(&mut runs, sel, off, &w);
    }
    runs
}

/// The two recording calls of the staged copies: the tape (`self.vk`, AGENTS.md rule 10) in the
/// renderer; a tape store in the tests.
pub(crate) trait Cmds {
    /// # Safety
    /// As vkCmdUpdateBuffer: `cb` is recording, outside a render pass; `buf` has TRANSFER_DST and
    /// holds `off + data.len()` bytes; offset and length are multiples of 4, the length 1..=65536.
    unsafe fn update(&self, cb: vk::CommandBuffer, buf: vk::Buffer, off: u64, data: &[u8]);
    /// # Safety
    /// As vkCmdPipelineBarrier2 on a recording `cb`.
    unsafe fn barrier2(&self, cb: vk::CommandBuffer, di: &vk::DependencyInfo<'_>);
}

impl Cmds for crate::tape::Tape {
    unsafe fn update(&self, cb: vk::CommandBuffer, buf: vk::Buffer, off: u64, data: &[u8]) {
        // SAFETY: the caller's contract.
        unsafe { self.cmd_update_buffer(cb, buf, off, data) }
    }
    unsafe fn barrier2(&self, cb: vk::CommandBuffer, di: &vk::DependencyInfo<'_>) {
        // SAFETY: the caller's contract.
        unsafe { self.cmd_pipeline_barrier2(cb, di) }
    }
}

/// Records `runs` into `cb` (`bufs`: the buffers by `sel`). Returns the calls made.
///
/// # Safety
/// `cb` is recording, outside a render pass; every run lies inside its buffer, which has
/// TRANSFER_DST (dbuf0 and the stride table are made with it, lib.rs).
pub(crate) unsafe fn emit(c: &impl Cmds, cb: vk::CommandBuffer, bufs: [vk::Buffer; 3], runs: &[Run]) -> u32 {
    for r in runs {
        // SAFETY: the caller's contract; `merge` keeps runs on 4 bytes and at most MAX_UPDATE.
        unsafe { c.update(cb, bufs[r.sel as usize], r.off, &r.bytes) };
    }
    runs.len() as u32
}

/// The barrier after `emit`: the updates (transfer writes) before every later read of the
/// descriptor buffer (descriptor reads go through the scalar cache: named explicitly rather than
/// left to the setup's closing legacy MEMORY_READ barrier) and of the stride table (read as a
/// storage buffer). No HOST_READ: nothing reads the bytes back on the CPU (Fable, against Neon's
/// change 7).
///
/// # Safety
/// `cb` is recording, outside a render pass.
pub(crate) unsafe fn barrier(c: &impl Cmds, cb: vk::CommandBuffer) {
    let m = [vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::DESCRIPTOR_BUFFER_READ_EXT | vk::AccessFlags2::SHADER_STORAGE_READ)];
    // SAFETY: the caller's contract.
    unsafe { c.barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&m)) };
}

/// Set 0's geometry (`boff`, `dsz`, `desc_counts`): where a slot's descriptors lie in `dbuf0`.
#[derive(Clone, Copy)]
pub(crate) struct Geo {
    pub boff: [u64; 2],
    pub dsz: [u64; 2],
    pub cnt: [u32; 2],
}

/// The slot whose position holds byte `off` of buffer `sel` (Neon's change 5): in `dbuf0` either
/// binding, in either order and with padding between them (`layout::check_strides` allows both),
/// a raw twin (`index + RAW_TWIN` of binding 1) as its slot; in the stride table both halves
/// (stride entries by 4 bytes, view addresses by 8). None: padding, past the end, or the sampler
/// buffer (never staged).
pub(crate) fn slot_of(g: &Geo, sel: u8, off: u64) -> Option<u32> {
    match sel {
        0 => {
            for b in 0..2 {
                let (start, d) = (g.boff[b], g.dsz[b]);
                if off >= start && off < start + u64::from(g.cnt[b]) * d {
                    let i = ((off - start) / d) as u32;
                    return Some(if b == 1 && i >= RAW_TWIN { i - RAW_TWIN } else { i });
                }
            }
            None
        }
        2 if off < VIEW_ADDRESSES => Some((off / 4) as u32),
        2 if off < SLOT_STRIDES_BYTES => Some(((off - VIEW_ADDRESSES) / 8) as u32),
        _ => None,
    }
}

/// Change 10 of the ruling: what `slot` let go at its reset was tagged `tag` (`reset`); when the
/// staging's carrier is later (a setup flush with no lists open came between, which moves no tags),
/// every object tagged `tag` waits for the carrier instead. Returns the objects moved; None when
/// nothing is raised.
pub(crate) fn raise_to<'a>(reset: Option<(u32, u64)>, slot: u32, carrier: u64, tags: impl Iterator<Item = &'a mut u64>) -> Option<u64> {
    let (s, tag) = reset?;
    if s != slot || tag >= carrier {
        return None;
    }
    Some(crate::retire::move_tag(tags, tag, carrier))
}

/// The counts of the stats line part (`report`).
#[derive(Default)]
pub(crate) struct Counts {
    /// Hold case by memory source: arena piece, memory of its own, linear in place.
    pub hold: [u64; 3],
    /// Of those, in Live's retry pass.
    pub retry: u64,
    /// Of those, what the slot showed before: nothing, an image, a buffer.
    pub showed: [u64; 3],
    /// Of those, a texture whose first fill is still owed.
    pub fill_owed: u64,
    /// Guard case by entry: image descriptor, null job, other bytes, buffer view job.
    pub guard: [u64; 4],
    /// Buffer view jobs of a pending slot run on the renderer (not the helper), nanoseconds.
    pub view_ns: u64,
    /// Hold cases held as before instead (mode 1): the setup buffer could not be opened; a slot
    /// outside the primary heap or at or above RAW_TWIN; not live, direct and batched; linear in
    /// place kept on hold (DIAG only).
    pub held: [u64; 4],
    /// Guard writes whose setup buffer could not be opened: waited for the slot's carrier.
    pub waited: u64,
    pub recs: u64,
    pub updates: u64,
    pub carriers: u64,
    /// Setup buffers opened only for staged copies (mode 0: that would have been): hold, guard case.
    pub only: [u64; 2],
    /// Change 10: slots whose let-go objects were raised to the carrier, and the objects moved.
    pub raised: (u64, u64),
    /// Longest time a slot stayed pending, in submissions.
    pub longest: u64,
    /// Most slot writes staged in one present, and this present's so far.
    pub present_max: u64,
    pub present_now: u64,
}

/// The staged records of the open setup buffer and the pending slots.
#[derive(Default)]
pub(crate) struct Stage {
    /// `VKB_DESC_ORDERED` (`mode`, set by `stage_init`; 0 until then, so nothing is staged before it).
    pub mode: u8,
    /// Records the open setup buffer will carry, in the renderer's order.
    recs: Vec<Rec>,
    /// Their carrier (valid while `recs` is not empty).
    carrier: u64,
    /// Slot -> the carrier of its last staged bytes, until the timeline passes it. The truth;
    /// the pending bit in `SlotMasks` is its cache.
    pending: HashMap<u32, u64>,
    /// The slots made pending per carrier, in carrier order.
    by_carrier: VecDeque<(u64, Vec<u32>)>,
    /// The open setup buffer was opened by a staging (mode 1), or would have been (mode 0).
    pub opened: Option<Case>,
    /// The slot the hold site is writing (its bytes are the hold case, not the guard).
    pub hold_slot: Option<u32>,
    /// Mode 0: the slot the hold site held that mode 1 would have staged (pending after the hold).
    pub would: Option<u32>,
    /// The last `slot_reset`: (slot, the tag of what it let go).
    pub reset: Option<(u32, u64)>,
    /// Live's retry pass is under way.
    pub retry_pass: bool,
    pub n: Counts,
}

impl Stage {
    /// Whether any slot is pending.
    #[inline]
    pub fn any(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn recs_empty(&self) -> bool {
        self.recs.is_empty()
    }

    /// Adds a record for `carrier`. Err: the records held are for another carrier (they outlived
    /// the submission that should have taken them).
    pub fn push(&mut self, carrier: u64, rec: Rec) -> Result<(), String> {
        if !self.recs.is_empty() && self.carrier != carrier {
            return Err(format!("{} records for serial {}, staging for {carrier}", self.recs.len(), self.carrier));
        }
        self.carrier = carrier;
        self.recs.push(rec);
        self.n.recs += 1;
        Ok(())
    }

    /// `slot` is pending until the timeline passes `carrier` (a later carrier moves it).
    pub fn pend(&mut self, slot: u32, carrier: u64) {
        if self.pending.insert(slot, carrier) == Some(carrier) {
            return;
        }
        match self.by_carrier.back_mut() {
            Some((c, v)) if *c == carrier => v.push(slot),
            _ => self.by_carrier.push_back((carrier, vec![slot])),
        }
    }

    /// The records as runs, with their carrier and record count; None when there are none.
    pub fn take(&mut self) -> Option<(u64, Vec<Run>, usize)> {
        if self.recs.is_empty() {
            return None;
        }
        let runs = merge(&self.recs);
        let n = self.recs.len();
        self.recs.clear();
        self.n.carriers += 1;
        self.n.updates += runs.len() as u64;
        Some((self.carrier, runs, n))
    }

    /// The timeline passed `done` (the renderer is at `serial`): the slots no longer pending.
    pub fn retire(&mut self, done: u64, serial: u64) -> Vec<u32> {
        let mut out = Vec::new();
        while self.by_carrier.front().is_some_and(|(c, _)| *c <= done) {
            let (c, slots) = self.by_carrier.pop_front().expect("checked");
            for s in slots {
                if self.pending.get(&s) == Some(&c) {
                    self.pending.remove(&s);
                    out.push(s);
                }
            }
            // Submissions made since the staging (at `c - 1`).
            self.n.longest = self.n.longest.max(serial + 1 - c.min(serial + 1));
        }
        out
    }

    /// The device is gone: nothing will be submitted.
    pub fn clear(&mut self) -> Vec<u32> {
        self.recs.clear();
        self.by_carrier.clear();
        self.pending.drain().map(|(s, _)| s).collect()
    }

    /// The stats line's part.
    pub fn report(&self, mode: u8) -> String {
        let n = &self.n;
        let h: u64 = n.hold.iter().sum();
        let g: u64 = n.guard.iter().sum();
        let verb = if mode == 1 { "staged" } else { "would stage" };
        format!(
            "desc-ordered (VKB_DESC_ORDERED={mode}): {verb} {} = hold case {h} (arena {} / own memory {} / linear in place {}; retry pass {}; showed before nothing {} / image {} / buffer {}; first fill still owed {}) + guard {g} (image {} / null {} / bytes {} / buffer view {}; buffer views run on the renderer {} us); held instead: setup not opened {}, outside the primary heap {}, not live direct batched {}, linear kept on hold {}; guard waited for its carrier {}; records {}, update calls {}, carriers {}; setups opened only for staged copies: hold case {} / guard case {}; max staged in one present {}; longest pending {} submissions; retire tags raised to the carrier {} slots ({} objects)",
            h + g,
            n.hold[0], n.hold[1], n.hold[2], n.retry, n.showed[0], n.showed[1], n.showed[2], n.fill_owed,
            n.guard[0], n.guard[1], n.guard[2], n.guard[3], n.view_ns / 1000,
            n.held[0], n.held[1], n.held[2], n.held[3], n.waited,
            n.recs, n.updates, n.carriers, n.only[0], n.only[1], n.present_max, n.longest, n.raised.0, n.raised.1,
        )
    }
}

impl VulkanBackend {
    pub(crate) fn geo(&self) -> Geo {
        Geo { boff: std::array::from_fn(|i| self.boff.get(i).copied().unwrap_or(0)), dsz: self.dsz, cnt: crate::layout::desc_counts(self.cfg.heap_slots) }
    }

    /// Live's retry pass (`retry_slot_reads`) begins or ends.
    pub fn retry_pass(&mut self, on: bool) {
        self.aside.borrow_mut().stage.retry_pass = on;
    }

    /// Whether the retry pass is under way (`retry_pass`).
    pub fn in_retry_pass(&self) -> bool {
        self.aside.borrow().stage.retry_pass
    }

    /// `slot_reset` let go of what `index` showed, tagged `serial + 1`.
    #[inline]
    pub(crate) fn stage_reset(&mut self, index: u32) {
        self.aside.borrow_mut().stage.reset = Some((index, self.serial + 1));
    }

    /// The slot write ends (`write_slot`).
    #[inline]
    pub(crate) fn stage_write_end(&mut self) {
        let mut a = self.aside.borrow_mut();
        a.stage.hold_slot = None;
        a.stage.reset = None;
    }

    /// The hold site's route for slot `index` (title address `addr`) of an image made while
    /// batches the GPU has not passed may run, from memory `src`, of resource `resource`;
    /// `shown_before`: the slot's `slotcache` flags before this write. Counted in both modes.
    /// `Route::Stage`: the slot is pending, and the caller's writes of it go to the setup buffer.
    pub(crate) fn stage_hold(&mut self, addr: u64, index: u32, src: Source, resource: u64, shown_before: u8) -> Route {
        let m = self.aside.borrow().stage.mode;
        let primary = stageable(addr, self.primary_view_heap, index, true);
        if !stageable(addr, self.primary_view_heap, index, self.live && self.direct && self.batch) {
            if m == 1 {
                // Held as before, counted (ruling change 2): no pending bit above RAW_TWIN, and the
                // primary heap is the one whose slots live writes through `slot_index`.
                self.aside.borrow_mut().stage.n.held[if primary { 2 } else { 1 }] += 1;
            }
            return Route::Hold;
        }
        let r = route(m, true, true);
        let open_now = self.setup.is_none();
        if r == Route::Stage && open_now && self.record_setup(|_, _| {}).is_err() {
            // Today's hold instead: never a direct write, never a dropped record (ruling change 3).
            self.aside.borrow_mut().stage.n.held[0] += 1;
            return Route::Hold;
        }
        let owed = self.first_fill_owed(resource);
        let mut a = self.aside.borrow_mut();
        let s = &mut a.stage;
        if open_now && s.opened.is_none() {
            s.opened = Some(Case::Hold);
        }
        s.n.hold[src as usize] += 1;
        s.n.retry += u64::from(s.retry_pass);
        let was = if shown_before & slotcache::FLAG_IMAGE != 0 {
            1
        } else if shown_before & slotcache::FLAG_BUFFER != 0 {
            2
        } else {
            0
        };
        s.n.showed[was] += 1;
        s.n.fill_owed += u64::from(owed);
        s.n.present_now += 1;
        if r == Route::Hold {
            // Mode 0: pending (counting only) once the hold has written its null.
            s.would = Some(index);
            return Route::Hold;
        }
        s.hold_slot = Some(index);
        drop(a);
        self.stage_mark(index);
        Route::Stage
    }

    /// Mode 0, after the hold: the slot mode 1 would have staged is pending (counting only).
    pub(crate) fn stage_hold_done(&mut self) {
        let would = self.aside.borrow_mut().stage.would.take();
        if let Some(index) = would {
            self.stage_mark(index);
        }
    }

    /// `slot` is pending until the next submission (its carrier) ran; what its reset let go waits
    /// for that submission too (`raise_to`).
    fn stage_mark(&mut self, slot: u32) {
        let carrier = self.serial + 1;
        let reset = {
            let mut a = self.aside.borrow_mut();
            a.stage.pend(slot, carrier);
            a.dirty.set_pending(slot);
            a.stage.reset
        };
        let tags = self.retired.iter_mut().map(|r| &mut r.0).chain(self.exact.later_tags());
        if let Some(moved) = raise_to(reset, slot, carrier, tags) {
            let mut a = self.aside.borrow_mut();
            a.stage.n.raised.0 += 1;
            a.stage.n.raised.1 += moved;
            a.stage.reset = Some((slot, carrier));
        }
    }

    /// Whether `slot` is pending (the guard's test: the bit, no map lookup).
    #[inline]
    pub(crate) fn stage_pending(&self, slot: u32) -> bool {
        self.aside.borrow().dirty.pending(slot)
    }

    /// A guard write of `slot` by `entry` (0 image descriptor, 1 null job, 2 other bytes, 3 buffer
    /// view job): counted, unless it is the hold site's own slot.
    pub(crate) fn stage_guard_count(&self, slot: u32, entry: usize) {
        let mut a = self.aside.borrow_mut();
        if a.stage.hold_slot == Some(slot) {
            return;
        }
        a.stage.n.guard[entry] += 1;
        a.stage.n.present_now += 1;
        // Mode 0: the setup buffer mode 1 would open for it (mode 1 counts where it opens one).
        if a.stage.mode == 0 && self.setup.is_none() && a.stage.opened.is_none() {
            a.stage.opened = Some(Case::Guard);
        }
    }

    /// The guard on the bytes' way in (`queue_write_raw`, before the helper's collect split):
    /// bytes of a pending slot go into the setup buffer behind its staged copy (mode 1). True:
    /// staged, the caller writes nothing.
    pub(crate) fn stage_guarded(&mut self, buf: vk::Buffer, off: u64, bytes: &[u8]) -> bool {
        let decided = {
            let a = self.aside.borrow();
            if a.stage.mode == 0 || !a.stage.any() {
                return false;
            }
            let Some(sel) = self.sel_of(buf) else { return false };
            (sel, guard(a.stage.mode, &a.dirty, &self.geo(), sel, off))
        };
        let (sel, slot) = match decided {
            (_, Guard::Pass) => return false,
            (sel, Guard::NoSlot) => {
                umem::loud::invariant("descriptor bytes at an offset that maps to no slot (staged-copy guard)", || format!("buffer {sel} +{off:#x} len {}", bytes.len()));
                return false;
            }
            (sel, Guard::Stage(slot)) => (sel, slot),
        };
        let open_now = self.setup.is_none();
        if open_now && self.record_setup(|_, _| {}).is_err() {
            // No setup buffer to stage into: the slot's carrier is submitted (records exist only in
            // an open setup), so wait for it to run; then the CPU write is the newest.
            self.stage_wait_carrier(slot);
            return false;
        }
        let rec = match Rec::new(sel, off, bytes) {
            Ok(r) => r,
            Err(e) => {
                umem::loud::invariant("staged descriptor bytes not on 4 bytes (vkCmdUpdateBuffer cannot take them)", || e);
                return false;
            }
        };
        let carrier = self.serial + 1;
        let mut a = self.aside.borrow_mut();
        if open_now && a.stage.opened.is_none() {
            a.stage.opened = Some(Case::Guard);
        }
        if let Err(e) = a.stage.push(carrier, rec) {
            umem::loud::invariant("staged descriptor records outlived their carrier", || e);
        }
        drop(a);
        self.stage_mark(slot);
        true
    }

    /// The guard could not open a setup buffer: waits (5 s) for the GPU to pass `slot`'s carrier.
    fn stage_wait_carrier(&mut self, slot: u32) {
        let carrier = self.aside.borrow().stage.pending.get(&slot).copied().unwrap_or(0);
        self.aside.borrow_mut().stage.n.waited += 1;
        let (sems, vals) = ([self.timeline], [carrier]);
        // SAFETY: the backend's own timeline semaphore; a host wait on it.
        let ok = unsafe { self.d.dev.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&sems).values(&vals), 5_000_000_000) }.is_ok();
        if !ok {
            self.fail("staged copy's carrier not passed in 5 s (a CPU write of its slot may be overwritten)", || format!("slot {slot} serial {carrier}"));
        }
        self.retire();
    }

    /// Before the setup buffer is taken (`take_setup`): counts a setup opened only for staged
    /// copies (mode 1: the staging's empty piece is its only work and it has no fills; mode 0: no
    /// setup work came at all), and checks that no record exists without a setup buffer.
    pub(crate) fn stage_setup_taken(&mut self) {
        let mut a = self.aside.borrow_mut();
        if self.setup.is_none() && !a.stage.recs_empty() {
            umem::loud::invariant("staged descriptor records without a setup buffer", || format!("{} records", a.stage.recs.len()));
        }
        let Some(case) = a.stage.opened.take() else { return };
        let only = if a.stage.mode == 0 { self.setup.is_none() } else { self.setup_ops == 1 && self.setup_fills.is_empty() };
        if only {
            a.stage.n.only[case as usize] += 1;
        }
    }

    /// In `take_setup`, at the end of the setup's last command buffer `cb` (after the fills, before
    /// its closing barrier): the staged records as vkCmdUpdateBuffer, then the descriptor barrier.
    pub(crate) fn stage_emit(&mut self, cb: vk::CommandBuffer) {
        let taken = self.aside.borrow_mut().stage.take();
        let Some((carrier, runs, _)) = taken else { return };
        if carrier != self.serial + 1 {
            // Records ride on the very next submission (the old bytes' objects live until then).
            umem::loud::invariant("staged descriptor bytes carried by a later submission than their own", || format!("staged for serial {carrier}, carried by {}", self.serial + 1));
        }
        let bufs = [self.dbuf0.buf, self.dbuf1.buf, self.strides.as_ref().map_or(vk::Buffer::null(), |b| b.buf)];
        let q = self.fill_clock_start(cb);
        self.cb_gen += 1;
        self.mark(cb, "op: staged descriptors");
        // SAFETY: `cb` is the setup's last command buffer, recording and outside any render pass;
        // the runs are inside dbuf0 and the stride table (`slot_of` found their slots), which have
        // TRANSFER_DST.
        let n = unsafe {
            let n = emit(&self.vk, cb, bufs, &runs);
            barrier(&self.vk, cb);
            n
        };
        self.mark(cb, "end");
        self.cb_gen += 1;
        if let Some(q) = q {
            self.fill_clock_end_as(cb, q, n, "gpu: staged descriptor updates (GPU time)");
        }
    }

    /// The timeline passed `done` (`retire`): slots whose carrier ran are no longer pending.
    pub(crate) fn stage_retire(&mut self, done: u64) {
        let mut a = self.aside.borrow_mut();
        if !a.stage.any() {
            return;
        }
        for s in a.stage.retire(done, self.serial) {
            a.dirty.clear_pending(s);
        }
    }

    /// The device is lost: nothing staged will run.
    pub(crate) fn stage_lost(&mut self) {
        let mut a = self.aside.borrow_mut();
        for s in a.stage.clear() {
            a.dirty.clear_pending(s);
        }
    }

    /// The present boundary (`held_read_present`).
    pub(crate) fn stage_present(&mut self) {
        let mut a = self.aside.borrow_mut();
        let n = &mut a.stage.n;
        n.present_max = n.present_max.max(std::mem::take(&mut n.present_now));
    }

    /// The stats line's part.
    pub fn stage_report(&self) -> String {
        let a = self.aside.borrow();
        a.stage.report(a.stage.mode)
    }

    /// The live path starts: `VKB_DESC_ORDERED` read (a bad value stops the start).
    pub fn stage_init(&mut self) {
        self.aside.borrow_mut().stage.mode = mode();
    }

    /// Change 10 of the ruling, at every submission that carries lists or the setup: the staged
    /// records went with the setup buffer `take_setup` just took; any left behind would reach the
    /// GPU after this submission, later than the old image they replace is kept alive for.
    pub(crate) fn stage_left_behind(&self, site: &'static str) {
        let a = self.aside.borrow();
        if !a.stage.recs_empty() {
            umem::loud::invariant("staged descriptor records left behind at a submission", || format!("{site}: serial {}", self.serial));
        }
    }

    /// Where no slot may be pending and no record open (`fill_array` at startup, the switch to
    /// direct descriptors, after the debug switch's drain): their writes are not guarded.
    pub(crate) fn stage_none_pending(&self, site: &'static str) {
        let a = self.aside.borrow();
        if a.stage.any() || !a.stage.recs_empty() {
            umem::loud::invariant("descriptor slots pending where none may be (staged copies)", || format!("{site}: serial {}", self.serial));
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod gpu_tests;
