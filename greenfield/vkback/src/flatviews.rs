//! The views over the title window: title memory by address (victory-shader `emit::shader`
//! `TITLE_ADDRESS_BITS`).
//!
//! umem binds every title mapping below `1 << umem::TITLE_ADDRESS_BITS` into one sparse buffer,
//! the title window, at byte = title address (device address = bias + title address, as buffer
//! views and root views already were). Shaders that read or write title memory by a 40-bit address
//! (the structure builder through its root views, the `global_*` walkers, the BVH node reads) pick
//! view `address >> FLAT_SLICE_BITS` at heap slot `mem_base + k` and read byte `address & (slice -
//! 1)` in it; slot `mem_base + FLAT_VIEWS` stays the null view (an address past the window), and
//! slot `mem_base + FLAT_PAST` is a small host-visible buffer where shaders count such accesses
//! with a recent address, per shader (`past_report`, every `PAST_EVERY` presents: rule 5/32). The window never moves, so
//! the views are written once, at setup.
//!
//! This replaces the t254 directory (title page -> copy number and offset), the copies' views (one
//! per umem chunk, rewritten as chunks came and went), the u253 missing-page notes and the
//! bounded-stores guard (flatimpl, 2026-11-29; learnings flatva.md and flatimpl.md). Mirror note
//! (rule 9): victory-gpu's `memory.rs` kept host copies of title memory with a directory because
//! D3D12 had no title-address view of its memory; the console's GPU reads the title's addresses
//! directly, which the window does too. A page nothing is bound to reads zeros: with always-bound
//! windows (`UMEM_SPARSE_DUMMY=1`, the default) it is bound to umem's 32 MiB zero dummy, so a write
//! there lands in the dummy, and the zero-check below finds and reports it (and zeroes it again);
//! with residency windows (`=0`) it reads zeros and drops writes (residencyNonResidentStrict,
//! measured in flatva).

use crate::VulkanBackend;
use ash::vk;

/// What this file keeps between presents (one field of the backend).
#[derive(Default)]
pub(crate) struct Flat {
    /// The past-the-window count shaders write and its value at the last report.
    past: Option<crate::dev::Buf>,
    past_seen: u32,
    /// Per entry of the count's per-shader table: its count at the last report.
    past_counts: Vec<u32>,
    /// The zero-check, with umem's always-bound windows only (`UMEM_SPARSE_DUMMY=1`).
    zero: Option<ZeroCheck>,
}

/// The zero-check: umem's always-bound title windows bind every hole to one 32 MiB block of zeros
/// (umem dummy.rs). A GPU write into a hole is not dropped there, as it was on an unbound page: it
/// lands in the dummy and every hole then reads it at the same offset modulo 32 MiB. Every `PAST_EVERY`
/// presents a small compute pass (shaders/zerocheck.comp) counts the dummy's non-zero dwords into a
/// host-visible buffer, read once the timeline passed that work (no wait on the renderer or present
/// thread, rule 11). A hit is a rule-32 error, and the dummy is zeroed again.
pub(crate) struct ZeroCheck {
    pipe: vk::Pipeline,
    layout: vk::PipelineLayout,
    /// count, first (dword index), value: written by the pass, reset by the CPU once it was read.
    out: crate::dev::Buf,
    dummy: umem::ZeroDummy,
    /// The timeline serial after which the check recorded last is done (None: none in flight).
    pending: Option<u64>,
    /// A hit was read: the next pass zeroes the dummy first.
    rezero: bool,
    runs: u64,
    hits: u64,
    /// The last hit: non-zero dwords, byte offset in the dummy of the first, its value.
    last: Option<(u32, u64, u32)>,
}

impl ZeroCheck {
    /// The result buffer before a check: count 0, first at its highest (atomicMin), value 0.
    fn reset(&self) {
        let p = self.out.ptr as *mut u32;
        // SAFETY: host-visible and ZERO_OUT_BYTES long; called only while no GPU work uses it (made, or
        // the check that wrote it is done).
        unsafe {
            p.write_volatile(0);
            p.add(1).write_volatile(u32::MAX);
            p.add(2).write_volatile(0);
        }
    }
}

/// Bytes of the zero-check's result: count, first, value (and a spare dword).
const ZERO_OUT_BYTES: u64 = 16;
/// The kind of the zero-check's rule-32 error (`umem::loud`).
pub(crate) const ZERO_HIT: &str = "GPU write to unbound title memory (zero dummy changed)";

/// Title bytes per view (2 GiB): a view's byte offset is a 32-bit number and a view is at most
/// 4 GiB long (victory-shader `FLAT_SLICE_BITS`; `tests::flat_views_match_the_translator`).
pub(crate) const FLAT_SLICE_BITS: u32 = 31;
/// Views over the title window.
pub(crate) const FLAT_VIEWS: u32 = 1 << (umem::TITLE_ADDRESS_BITS - FLAT_SLICE_BITS);
/// Bytes of each view: its slice and 64 KiB more, so an access of several dwords that begins at a
/// slice's end stays in one view (the last view ends with the window).
pub(crate) const FLAT_VIEW_BYTES: u64 = (1 << FLAT_SLICE_BITS) + (1 << 16);
/// Slot (after `mem_base`) of the past-the-window count (victory-shader `FLAT_PAST`).
pub(crate) const FLAT_PAST: u32 = FLAT_VIEWS + 1;
/// The count's per-shader table (victory-shader `FLAT_PAST_TABLE`, `FLAT_PAST_ENTRIES`): from this byte,
/// entries of four dwords by container id: count, id, a recent address (low, high).
pub(crate) const FLAT_PAST_TABLE: u32 = 64;
pub(crate) const FLAT_PAST_ENTRIES: u32 = 1024;
/// Presents between two reports of the count (one line each, so the log stays small).
const PAST_EVERY: u64 = 150;
const FLAT_PAST_BYTES: u64 = FLAT_PAST_TABLE as u64 + FLAT_PAST_ENTRIES as u64 * 16;
/// Heap slots from `mem_base` on: the views, the null view and the count.
pub(crate) const SLOTS: u32 = FLAT_PAST + 1;

/// View `k`: its first byte in the window and its length.
pub(crate) fn view_range(k: u32) -> (u64, u64) {
    let start = u64::from(k) << FLAT_SLICE_BITS;
    (start, FLAT_VIEW_BYTES.min((1u64 << umem::TITLE_ADDRESS_BITS) - start))
}

impl VulkanBackend {
    /// Writes the views over the title window into both raw-buffer bindings (4 read-only, 5
    /// writable: a program that never stores by address loads through binding 4, a load the host
    /// compiler may reorder). Without umem's title window (no title memory, or umem not in sparse
    /// mode) nothing is written: every access by address then reads the null descriptors the heap
    /// was filled with, which is a rule-32 error, logged.
    pub(crate) fn write_flat_views(&mut self) {
        let Some((_, da)) = self.tm.as_ref().and_then(|t| t.m.title_window()) else {
            if self.tm.is_some() {
                self.fail("no title window: title memory by address reads zeros", || "umem has no sparse title window".into());
            }
            return;
        };
        let base = self.mem_base;
        for k in 0..FLAT_VIEWS {
            let (start, len) = view_range(k);
            let blob = self.buf_blob(crate::descjob::BufTy::Storage, da + start, len, vk::Format::UNDEFINED);
            self.queue_desc(1, base + k, &blob);
        }
        match self.d.buffer_readback(FLAT_PAST_BYTES, vk::BufferUsageFlags::STORAGE_BUFFER) {
            Ok(b) => {
                // SAFETY: host-visible and FLAT_PAST_BYTES long; no GPU work names it yet.
                unsafe { std::ptr::write_bytes(b.ptr, 0, FLAT_PAST_BYTES as usize) };
                let blob = self.buf_blob(crate::descjob::BufTy::Storage, b.addr, FLAT_PAST_BYTES, vk::Format::UNDEFINED);
                self.queue_desc(1, base + FLAT_PAST, &blob);
                self.flat.past = Some(b);
            }
            Err(e) => self.fail("no past-the-window count buffer: such accesses go uncounted", || e),
        }
        if let Some(dummy) = self.tm.as_ref().and_then(|t| t.m.zero_dummy()) {
            match self.zero_check_new(dummy) {
                Ok(z) => self.flat.zero = Some(z),
                Err(e) => self.fail("no zero-check: GPU writes into holes of the title windows go unseen", || e),
            }
        }
    }

    /// The zero-check's pipeline and result buffer.
    fn zero_check_new(&self, dummy: umem::ZeroDummy) -> Result<ZeroCheck, String> {
        let code: Vec<u32> = include_bytes!(concat!(env!("OUT_DIR"), "/zerocheck.spv")).chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let dev = &self.d.dev;
        // SAFETY: plain object creation on the live device; every object is destroyed in `flat_free`
        // or on the error paths here.
        unsafe {
            let m = dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(|e| e.to_string())?;
            let pr = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(24)];
            let layout = match dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&pr), None) {
                Ok(l) => l,
                Err(e) => {
                    dev.destroy_shader_module(m, None);
                    return Err(e.to_string());
                }
            };
            let ci = vk::ComputePipelineCreateInfo::default().stage(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(c"main")).layout(layout);
            let made = dev.create_compute_pipelines(vk::PipelineCache::null(), &[ci], None);
            dev.destroy_shader_module(m, None);
            let pipe = match made {
                Ok(p) => p[0],
                Err((_, e)) => {
                    dev.destroy_pipeline_layout(layout, None);
                    return Err(e.to_string());
                }
            };
            let out = match self.d.buffer_readback(ZERO_OUT_BYTES, vk::BufferUsageFlags::STORAGE_BUFFER) {
                Ok(b) => b,
                Err(e) => {
                    dev.destroy_pipeline(pipe, None);
                    dev.destroy_pipeline_layout(layout, None);
                    return Err(e);
                }
            };
            let z = ZeroCheck { pipe, layout, out, dummy, pending: None, rezero: false, runs: 0, hits: 0, last: None };
            z.reset();
            Ok(z)
        }
    }

    /// Records one zero-check pass into `cb` (through the tape, rule 10): the dummy zeroed first after a
    /// hit, the count, the first non-zero value, and a barrier that makes the result visible to the host.
    fn zero_record(&self, z: &ZeroCheck, cb: vk::CommandBuffer) {
        let d = z.dummy;
        let push = |mode: u32| -> Vec<u8> {
            let mut v: Vec<u8> = [d.device_address, z.out.addr].iter().flat_map(|a| a.to_le_bytes()).collect();
            v.extend(((d.size / 4) as u32).to_le_bytes());
            v.extend(mode.to_le_bytes());
            v
        };
        type S = vk::PipelineStageFlags;
        type A = vk::AccessFlags;
        let barrier = |s: S, sa: A, t: S, ta: A| {
            let b = vk::MemoryBarrier::default().src_access_mask(sa).dst_access_mask(ta);
            // SAFETY: `cb` is recording (the caller's setup or one-shot buffer).
            unsafe { self.vk.cmd_pipeline_barrier(cb, s, t, vk::DependencyFlags::empty(), &[b], &[], &[]) };
        };
        // Every earlier write (through the windows, into holes) before the reads.
        barrier(S::ALL_COMMANDS, A::MEMORY_WRITE, S::TRANSFER | S::COMPUTE_SHADER, A::MEMORY_READ | A::MEMORY_WRITE);
        // SAFETY: `cb` is recording; the dummy buffer lives as long as umem's Memory, which the backend
        // holds (`tm`), and `out` is ours; push constants match the layout (24 bytes).
        unsafe {
            if z.rezero {
                self.vk.cmd_fill_buffer(cb, d.buffer, 0, d.size, 0);
                barrier(S::TRANSFER, A::TRANSFER_WRITE, S::COMPUTE_SHADER, A::SHADER_READ | A::SHADER_WRITE);
            }
            self.vk.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, z.pipe);
            self.vk.cmd_push_constants(cb, z.layout, vk::ShaderStageFlags::COMPUTE, 0, &push(0));
            self.vk.cmd_dispatch(cb, 128, 1, 1);
            barrier(S::COMPUTE_SHADER, A::SHADER_WRITE, S::COMPUTE_SHADER, A::SHADER_READ | A::SHADER_WRITE);
            self.vk.cmd_push_constants(cb, z.layout, vk::ShaderStageFlags::COMPUTE, 0, &push(1));
            self.vk.cmd_dispatch(cb, 1, 1, 1);
        }
        barrier(S::COMPUTE_SHADER, A::SHADER_WRITE, S::HOST, A::HOST_READ);
    }

    /// At every present (live.rs): reads a check whose work the timeline passed (no wait), and every
    /// `PAST_EVERY` presents starts the next one in the setup buffer, sent at once (`flush_setup`, which
    /// hands it to the submission thread). A hit gives the line for the log (the rule-32 error is raised
    /// in `zero_read`).
    pub(crate) fn zero_check(&mut self, present: u64) -> Option<String> {
        let z = self.flat.zero.as_ref()?;
        let line = match z.pending {
            Some(serial) if self.completed_serial() >= serial => self.zero_read(),
            _ => None,
        };
        if present.is_multiple_of(PAST_EVERY) && self.flat.zero.as_ref().is_some_and(|z| z.pending.is_none()) {
            self.zero_start();
        }
        line
    }

    /// Records a check and sends it; `pending` is the serial that carries it.
    fn zero_start(&mut self) {
        if self.lost || self.flat.zero.is_none() {
            return;
        }
        let serial = if self.live {
            // The setup buffer is a real command buffer: the pass is recorded straight into it.
            if self.record_setup(|_, _| {}).is_err() {
                return;
            }
            let (Some(cb), Some(z)) = (self.setup, self.flat.zero.as_ref()) else { return };
            self.zero_record(z, cb);
            self.flush_setup();
            self.serial
        } else {
            let Some(z) = self.flat.zero.as_ref() else { return };
            if self.d.one_shot(|cb| self.zero_record(z, cb)).is_err() {
                return;
            }
            0
        };
        if let Some(z) = self.flat.zero.as_mut() {
            z.rezero = false;
            z.pending = Some(serial);
        }
    }

    /// The result of the check in flight, now done: counted; a hit is a rule-32 error, and the next
    /// check zeroes the dummy first. The result buffer is reset for the next check.
    fn zero_read(&mut self) -> Option<String> {
        let z = self.flat.zero.as_mut()?;
        z.pending = None;
        z.runs += 1;
        let p = z.out.ptr as *const u32;
        // SAFETY: host-visible, coherent and ZERO_OUT_BYTES long; the GPU work that wrote it is done (the
        // timeline passed its serial, or the one-shot waited) and its barrier made it visible to the host.
        let (count, first, value) = unsafe { (p.read_volatile(), p.add(1).read_volatile(), p.add(2).read_volatile()) };
        z.reset();
        if count == 0 {
            return None;
        }
        z.hits += 1;
        z.rezero = true;
        let offset = u64::from(first) * 4;
        z.last = Some((count, offset, value));
        let (runs, hits) = (z.runs, z.hits);
        let line = format!("vkback: the zero dummy of the title windows has {count} non-zero dwords, the first at byte {offset:#x} of {:#x} = {value:#x}: every hole of the windows reads it at that offset modulo the dummy's size (check {runs}, {hits} with a hit; zeroed again by the next check)", z.dummy.size);
        umem::loud::fail(ZERO_HIT, || line.clone());
        Some(line)
    }

    /// Teardown (the backend's drop, after its queue went idle): a check in flight is read, then one
    /// more check runs and is waited for (`one_shot`), so a stray write in the last seconds is seen too.
    pub(crate) fn zero_check_final(&mut self) {
        if self.lost || self.flat.zero.is_none() {
            return;
        }
        let pending = self.flat.zero.as_ref().and_then(|z| z.pending);
        if pending.is_some_and(|serial| self.completed_serial() >= serial) {
            self.zero_read();
        }
        let Some(z) = self.flat.zero.as_ref() else { return };
        let ok = self.d.one_shot(|cb| self.zero_record(z, cb));
        if let Err(e) = ok {
            umem::warn(&format!("vkback: the zero-check at teardown did not run: {e}"));
            return;
        }
        if let Some(z) = self.flat.zero.as_mut() {
            z.rezero = false;
        }
        let hit = self.zero_read().is_some();
        if let Some(z) = self.flat.zero.as_ref() {
            umem::warn(&format!("vkback: zero-check at teardown: {} ({} checks in the run, {} with non-zero words)", if hit { "NON-ZERO" } else { "clean" }, z.runs, z.hits));
        }
    }

    /// For the umem stats line: the zero-check's runs and hits so far.
    pub(crate) fn zero_check_report(&self) -> String {
        match &self.flat.zero {
            Some(z) => format!("zero dummy checks {} (non-zero {})", z.runs, z.hits),
            None => "zero dummy checks none (no dummy: UMEM_SPARSE_DUMMY=0)".into(),
        }
    }

    /// The last zero-check hit: non-zero dwords, byte offset of the first in the dummy, its value (tests).
    #[cfg(test)]
    pub(crate) fn zero_check_last(&self) -> Option<(u32, u64, u32)> {
        self.flat.zero.as_ref().and_then(|z| z.last)
    }

    /// Frees what this file made (the backend's drop).
    pub(crate) fn flat_free(&mut self) {
        if let Some(b) = self.flat.past.take() {
            self.d.free_buf(b);
        }
        if let Some(z) = self.flat.zero.take() {
            // SAFETY: the queue is idle (the backend's drop waited for it), so no pass uses these.
            unsafe {
                self.d.dev.destroy_pipeline(z.pipe, None);
                self.d.dev.destroy_pipeline_layout(z.layout, None);
            }
            self.d.free_buf(z.out);
        }
    }

    /// Every `PAST_EVERY` presents (live.rs): accesses by address at or past the title window's end since
    /// the last report (a 40-bit pointer past 2^37: stale or corrupt title data, title-crash.md), with a recent
    /// address, and per shader (the first 8 hex digits of its shader-store key) since the last report,
    /// the eight with the most. A rule-32 error (`umem::loud`: logged, counted, an abort under
    /// VKB_STRICT=1).
    pub(crate) fn past_report(&mut self, present: u64) -> Option<String> {
        if !present.is_multiple_of(PAST_EVERY) {
            return None;
        }
        let p = self.flat.past.as_ref().map(|b| b.ptr as *const u32)?;
        // SAFETY: host-visible and coherent, FLAT_PAST_BYTES long; the GPU writes it with atomics and
        // plain stores (a torn sample only mislabels one address).
        let rd = |i: usize| unsafe { std::ptr::read_volatile(p.add(i)) };
        let (n, lo, hi) = (rd(0), rd(1), rd(2));
        if n == self.flat.past_seen {
            return None;
        }
        let new = n.wrapping_sub(self.flat.past_seen);
        self.flat.past_seen = n;
        self.flat.past_counts.resize(FLAT_PAST_ENTRIES as usize, 0);
        let mut per: Vec<(u32, u32, u64)> = vec![];
        for e in 0..FLAT_PAST_ENTRIES as usize {
            let w = FLAT_PAST_TABLE as usize / 4 + e * 4;
            let c = rd(w);
            let d = c.wrapping_sub(self.flat.past_counts[e]);
            if d != 0 {
                self.flat.past_counts[e] = c;
                per.push((d, rd(w + 1), u64::from(rd(w + 3)) << 32 | u64::from(rd(w + 2))));
            }
        }
        per.sort_by_key(|e| std::cmp::Reverse(e.0));
        let shaders: Vec<String> = per
            .iter()
            .take(8)
            .map(|(d, id, a)| format!("{} +{d} ({a:#x})", id.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>()))
            .collect();
        let line = format!(
            "vkback live: past the title window: {new} accesses in the last {PAST_EVERY} presents ({n} in all), a recent address {:#x}; by shader ({} with any): {}",
            u64::from(hi) << 32 | u64::from(lo),
            per.len(),
            shaders.join(", ")
        );
        umem::loud::fail("title memory by address at or past the title window's end (shaders read 0, stores dropped)", || line.clone());
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One address scheme, one set of facts (rule 3): the translator's, umem's and these agree.
    #[test]
    fn flat_views_match_the_translator() {
        use victory_shader::emit as e;
        assert_eq!(umem::TITLE_ADDRESS_BITS, e::TITLE_ADDRESS_BITS);
        assert_eq!(FLAT_SLICE_BITS, e::FLAT_SLICE_BITS);
        assert_eq!(FLAT_VIEWS, e::FLAT_VIEWS);
        assert_eq!(FLAT_VIEW_BYTES, e::FLAT_VIEW_BYTES);
        assert_eq!(FLAT_PAST, e::FLAT_PAST);
        assert_eq!(FLAT_PAST_TABLE, e::FLAT_PAST_TABLE);
        assert_eq!(FLAT_PAST_ENTRIES, e::FLAT_PAST_ENTRIES);
    }

    /// Test 7 of reviews/fable-residency-plan-20261204.md: a vkCmdFillBuffer through the title window
    /// into a page never bound lands in umem's zero dummy; the zero-check reports it (count, offset,
    /// value, a rule-32 error), the next check zeroes the dummy again and the hole reads zero. Needs the
    /// GPU: `cargo test -p vkback --lib -- --ignored a_write_into_a_hole --test-threads=1`.
    #[test]
    #[ignore = "needs the GPU (umem device)"]
    fn a_write_into_a_hole_is_reported_and_zeroed_again() {
        let mut live = crate::live::twinslots::setup();
        let be = &mut live.be;
        let m = be.tm.as_ref().expect("title memory").m.clone();
        let Some(dummy) = m.zero_dummy() else {
            println!("UMEM_SPARSE_DUMMY=0: no zero dummy, nothing to check");
            return;
        };
        assert!(be.flat.zero.is_some(), "the zero-check was made with the flat views");
        let (win, _) = m.title_window().expect("title window");
        // A page of window 0 nothing was ever bound to, off the dummy's start.
        let off: u64 = 0x13_0000_0000 + 0x1234_5000;
        let hits = umem::loud::count(ZERO_HIT);
        let fill = |be: &mut VulkanBackend| be.d.one_shot(|cb| unsafe { be.d.dev.cmd_fill_buffer(cb, win, off, 4096, 0xDEAD_BEEF) }).unwrap();
        fill(be);
        // A check starts at a present that is a multiple of PAST_EVERY and is read at a later one.
        let mut present = PAST_EVERY;
        let mut check = |be: &mut VulkanBackend| -> Option<String> {
            let mut line = be.zero_check(present);
            for _ in 0..500 {
                if be.flat.zero.as_ref().unwrap().pending.is_none() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                present += 1;
                line = line.or(be.zero_check(present));
            }
            assert!(be.flat.zero.as_ref().unwrap().pending.is_none(), "the check never completed");
            present = (present / PAST_EVERY + 1) * PAST_EVERY;
            line
        };
        let line = check(be).expect("the write into the hole is reported");
        println!("  {line}");
        assert_eq!(be.zero_check_last(), Some((1024, off % dummy.size, 0xDEAD_BEEF)), "count, byte offset in the dummy, value");
        assert_eq!(umem::loud::count(ZERO_HIT), hits + 1, "one rule-32 error");
        // The next check zeroes the dummy first and finds nothing.
        assert!(check(be).is_none(), "zeroed again");
        let z = be.flat.zero.as_ref().unwrap();
        assert_eq!((z.runs, z.hits), (2, 1));
        // The hole reads zero again.
        let rb = be.d.buffer_readback(4096, vk::BufferUsageFlags::TRANSFER_DST).unwrap();
        // SAFETY: host-visible, 4096 bytes, no GPU work names it yet.
        unsafe { std::ptr::write_bytes(rb.ptr, 0x5e, 4096) };
        be.d.one_shot(|cb| unsafe { be.d.dev.cmd_copy_buffer(cb, win, rb.buf, &[vk::BufferCopy { src_offset: off, dst_offset: 0, size: 4096 }]) }).unwrap();
        // SAFETY: the copy is done (one_shot waits for the queue); 1024 dwords.
        let hole = unsafe { std::slice::from_raw_parts(rb.ptr as *const u32, 1024) };
        assert!(hole.iter().all(|&v| v == 0), "the hole reads {:#x?}", hole.iter().find(|&&v| v != 0));
        be.d.free_buf(rb);
        // A second write is caught by the check at teardown too.
        fill(be);
        be.zero_check_final();
        assert_eq!(umem::loud::count(ZERO_HIT), hits + 2, "the final check sees the second write");
        // Leave the dummy zeroed for whatever runs next in this process.
        be.flat.zero.as_mut().unwrap().rezero = true;
        be.zero_check_final();
        assert_eq!(umem::loud::count(ZERO_HIT), hits + 2);
    }

    #[test]
    fn the_views_cover_the_window_and_end_with_it() {
        assert_eq!(FLAT_VIEWS, 64);
        assert_eq!(view_range(0), (0, (2 << 30) + (64 << 10)));
        assert_eq!(view_range(1).0, 2 << 30);
        let (start, len) = view_range(FLAT_VIEWS - 1);
        assert_eq!(start + len, 1 << 37, "the last view ends with the window");
        assert!(len < u64::from(u32::MAX), "a view fits a descriptor's range");
    }
}
