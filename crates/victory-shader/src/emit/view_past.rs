//! View indices at or past the host's view heap, counted for the host (rule 5/9: the view clamp is a
//! deviation that is counted, not silent).
//!
//! A view handle's title index at or past [`view_heap_limit`] reads the host's reserve slot, kept null
//! (the clamp: `Shader::heap_handle_at`, and `Lower::raw_twin` for raw twins). Here such indices are
//! counted into the raw buffer at the buffer family's slot `limit + VIEW_PAST` (`shader.rs`
//! [`VIEW_PAST`]), per shader, which vkback reports.
//!
//! Where the count goes: it needs a branch, and a handle is made in the middle of an instruction whose
//! caller keeps emitting into the block it had (many keep `let c = self.cur` across the handle). So
//! [`Lower::heap_view`] only notes the comparison, and [`Lower::count_views_past`] emits the count where
//! the current block dominates every place the noted handles were made: at the end of each IR block,
//! and at the end of a guarded region for the handles made inside it (`Lower::end_guarded`).
//!
//! Off by default: only while `shader::view_past_count_on` (`VICTORY_VIEW_PAST_COUNT=1`, kind `ab`;
//! its owner, reason and removal condition are there) does `heap_view` note anything, so with it
//! off no count block is emitted and the view clamp is the only change.
//!
//! Compute programs only. On RADV (Mesa 26.3) a store anywhere in a program counts, whether it ever
//! runs or not (`nir->info.writes_memory`): in a vertex or mesh program it turns off primitive culling
//! (`radv_consider_culling`: "if (nir->info.writes_memory) return false"), and in a pixel program
//! without `[earlydepthstencil]` it picks the late depth test (`radv_shader.c`, the DB_SHADER_CONTROL
//! z order; read in the source index, not measured here). A count that may cost every draw that much
//! is not worth its information. shortcut: graphics stages' view indices past the heap go uncounted (their clamp still
//! applies); the count there needs a stage that stores already, or a host-side check.

use super::super::shader::{FLAT_PAST_ENTRIES, FLAT_PAST_TABLE, VIEW_PAST, view_heap_limit, view_past_count_on};
use super::{Attr, Bin, Cast, Lower, Term, V, pred};
use crate::native::HwStage;
use crate::resource::Source;

impl Lower<'_> {
    /// The heap handle of descriptor `src` at title index `index` (`nonuniform`: each lane its own):
    /// the index's raw twin where it has one (`Lower::raw_twin`), clamped to the heap
    /// (`Shader::heap_handle_at`), and for a view (not a sampler) in a compute program, while the
    /// count is on ([`view_past_count_on`], off by default), the index noted for
    /// [`Lower::count_views_past`].
    pub(super) fn heap_view(&mut self, src: &Source, index: V, sampler: bool, nonuniform: bool, props: (u32, u32)) -> V {
        let limit = view_heap_limit();
        if !sampler && limit != 0 && self.x.native.stage == HwStage::Cs && view_past_count_on() {
            let k = self.s.m.i32(limit);
            let past = self.s.m.cmp(self.cur, pred::IUGE, index, k);
            self.views_past.push((index, past));
        }
        let (index, bounded) = self.raw_twin(src, index, sampler, props);
        self.s.heap_handle_at(self.cur, index, sampler, nonuniform, props, bounded)
    }

    /// Counts the view indices noted since the `from`th that are at or past the heap's limit: one
    /// branch, taken where any is, adds how many to the count and keeps the last such index. Goes on
    /// in another block (none when nothing was noted).
    pub(super) fn count_views_past(&mut self, from: usize) {
        if self.views_past.len() <= from {
            return;
        }
        let noted: Vec<(V, V)> = self.views_past.drain(from..).collect();
        let (c, i32t) = (self.cur, self.s.t.i32);
        let zero = self.s.m.i32(0);
        let (mut n, mut recent) = (zero, zero);
        for (index, past) in noted {
            let one = self.s.m.cast(c, Cast::ZExt, past, i32t);
            n = self.s.m.bin(c, Bin::Add, n, one);
            recent = self.s.m.select(c, past, index, recent);
        }
        let any = self.s.m.cmp(c, pred::NE, n, zero);
        let (then, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(any, then, join));
        self.cur = then;
        // Bounded: the count's slot lies past the reserve, where the clamp would send it.
        let slot = self.s.m.i32(view_heap_limit() + VIEW_PAST);
        let counter = self.s.heap_handle_at(then, slot, false, false, (11 | 0x1000, 0), true);
        self.count_past(counter, n, recent, zero);
        self.s.m.terminate(self.cur, Term::Br(join));
        self.cur = join;
        #[cfg(test)]
        {
            self.s.views_counted += 1;
        }
    }

    /// Adds `n` to a count of the [`FLAT_PAST`](super::super::shader::FLAT_PAST) layout behind handle
    /// `counter` and keeps `lo`, `hi` as its recent value, in the run's total (dwords 0-2) and in this
    /// shader's entry of the per-shader table (by container id: count, id, `lo`, `hi`).
    pub(super) fn count_past(&mut self, counter: V, n: V, lo: V, hi: V) {
        let c = self.cur;
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let (iu, zero, four, mask) = (self.s.m.undef(i32t), self.s.m.i32(0), self.s.m.i32(4), self.s.m.i8(3));
        self.s.op(c, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[counter, zero, zero, iu, iu, n]);
        self.s.op(c, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[counter, four, iu, lo, hi, iu, iu, mask, four]);
        let id = super::super::container_id();
        let entry = FLAT_PAST_TABLE + (id % FLAT_PAST_ENTRIES) * 16;
        let (at_count, at_rest, idv, mask3) = (self.s.m.i32(entry), self.s.m.i32(entry + 4), self.s.m.i32(id), self.s.m.i8(7));
        self.s.op(c, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[counter, zero, at_count, iu, iu, n]);
        self.s.op(c, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[counter, at_rest, iu, idv, lo, hi, iu, mask3, four]);
    }
}
