//! Live's slot reads (`SlotRead`s an Execute or a list call brings): the slot cache, the resolve and
//! `write_view`. Moved out of live.rs (AGENTS.md
//! rule 4).

use super::stalewords::{Bringer, Read};
use super::*;
use frame::views::ViewRef;

/// `VKB_EXECUTE_WORDS` (ab, default 1): `1` (and unset) leaves a list's record of a slot out where an Execute brought
/// the slot's words (`Live::older_record`); `0` writes the record over them. `0` counts fewer: the first older record
/// makes the words the list's, so the next ones of the slot are not counted until an Execute brings it again. Parsed
/// here; read once, at the start (`Live::new`), which any other value stops.
/// Owner: the one-frame sun loss. Reason: one binary for both arms of its gate. Removal: at the merge, the default
/// becomes plain code.
pub(super) fn execute_words(v: Option<&str>) -> Result<bool, String> {
    match v {
        None | Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(v) => Err(format!("VKB_EXECUTE_WORDS={v:?}: must be 0 or 1")),
    }
}

/// Lists' records that differ from the words an Execute brought (`Live::older_record`), since the last line.
#[derive(Debug, Default, PartialEq)]
pub(super) struct OlderRecords {
    /// The record shows nothing, the slot's words a view.
    pub(super) null_over_view: u64,
    pub(super) view_over_null: u64,
    pub(super) other: u64,
}

impl Live {
    /// The slots the backend did not write as their words say leave the cache (`uncache`); those
    /// nulled by a supersede leave it too and their words are remembered (`stale_words`).
    fn forget_slots(&mut self) {
        if self.be.superseded.is_empty() && self.be.uncache.is_empty() {
            return;
        }
        // (Those first: their words are read from the cache.)
        for a in self.be.superseded.drain(..) {
            self.stale_words.nulled(&mut self.slot_cache, a);
        }
        for a in self.be.uncache.drain(..) {
            self.slot_cache.remove(a);
        }
    }

    /// The slots to write again at this Execute, with the words title memory holds now: those
    /// refused for want of texture room now there is room, those held back for a new image, and
    /// those left null for a cause that can pass whose retry is due
    /// (`VulkanBackend::take_retry_slots`).
    pub(super) fn retry_slot_reads(&mut self) -> Vec<SlotRead> {
        let retry = self
            .be
            .take_retry_slots()
            .into_iter()
            .filter_map(|addr| {
                let mut b = [0u8; 12];
                if !peek_small(addr, &mut b) {
                    // Counted (rule 5; dropped without a word until 2026-11-28).
                    self.be.retry_dropped(addr, "slot to write again is no longer readable title memory (left as it is)");
                    return None;
                }
                Some(SlotRead { addr, words: std::array::from_fn(|i| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())) })
            })
            .collect();
        // (The retries that came due are uncached by `take_retry_slots`: out of the cache before
        // they are read, or the read is a cache hit and writes nothing.)
        self.forget_slots();
        retry
    }

    /// A list's record of primary slot `index` differs from the words an Execute brought. Whether it is left out.
    ///
    /// The console's GPU reads the slot when the list runs, so a draw sees title memory as of the Execute. That is
    /// what the index slots brought: victory-gpu syncs the heap inside the Execute, after every list of it was
    /// closed, and what it holds for sent is what it sent (docs/learnings/heap-sync.md). The record was read before,
    /// while the list was recorded: the title had not written the slot yet, or has changed it since. Written over the
    /// Execute's words it showed an older view, or none (the sun missing for one frame: DIRLUT's table, null first).
    /// The read counts as one of the words the slot has. `VKB_EXECUTE_WORDS=0`: written.
    ///
    /// The Execute's words can be behind title memory: a page the sync could not read is read at a later round, and a
    /// marked slot goes out with the next Execute. A list's newer record is left out until then too.
    fn older_record(&mut self, index: u32, r: &SlotRead) -> bool {
        let shows = |w: [u32; 3]| match self.table.resolve_ref(w) {
            // (A ray-tracing structure's view names no resource either.)
            ResolvedRef::View(ViewRef::Shader { desc: Some(d), .. }) if d[1] == crate::viewdesc::SRV_STRUCTURE => crate::viewdesc::structure(d) != 0,
            // (The title's null is a view of no resource.)
            ResolvedRef::View(ViewRef::Shader { resource: 0, .. } | ViewRef::Unordered { resource: 0, .. } | ViewRef::Constant { address: 0, .. }) => false,
            ResolvedRef::View(_) => true,
            _ => false,
        };
        *match (shows(r.words), shows(self.slot_cache.primary(index))) {
            (false, true) => &mut self.older_records.null_over_view,
            (true, false) => &mut self.older_records.view_over_null,
            _ => &mut self.older_records.other,
        } += 1;
        if let Some(t) = self.trace.as_mut() {
            use std::io::Write;
            let _ = writeln!(t, "    slot {:#x} {:x?} older than the Execute's {:x?}", r.addr, r.words, self.slot_cache.primary(index));
        }
        self.execute_words
    }

    pub(super) fn slot_reads(&mut self, slots: &[SlotRead], seq: u64) {
        if slots.is_empty() {
            return;
        }
        let t0 = crate::tick::Tick::now();
        // Latency trace: the split of a slot read pass that made images (`imgbatch`, image-create).
        let before = (crate::lat::on() && self.be.index_slots).then(|| (self.be.prof_snap(), crate::lat::thread_usage()));
        self.slot_reads_inner(slots, seq);
        if let Some((snap, use0)) = before {
            let wall = t0.elapsed();
            crate::lat::split_line("imgbatch", "be:  of which placed image creation (write_view)", 20, slots.len(), &snap, &self.be.prof_snap(), wall, use0);
        }
        // (Two labels: the slots an Execute brings, picked by index, are most of the writes.)
        self.be.pf(if self.be.index_slots { "live: slot_reads at Execute (index slots)" } else { "live: slot_reads in lists (resolve, cache, write_view)" }, t0);
    }

    fn slot_reads_inner(&mut self, slots: &[SlotRead], seq: u64) {
        self.ev_counts[4] += slots.len() as u64;
        // The descriptor words the GPU reads at this Execute: a remap changing that page is the
        // own-queue race the map-order counter was missing (PR #128's follow-up). One lock for all.
        crate::maporder::check_all(slots.iter().filter(|r| r.addr & DEDUPED == 0).map(|r| r.addr), 12, crate::maporder::SLOT);
        let (ps, pe) = self.be.primary_view_heap();
        self.slot_cache.set_primary(ps, pe, self.be.primary_synced);
        let tracing = self.trace.is_some();
        let index_slots = self.be.index_slots;
        // (The retries, between the same marks, bring what title memory holds at this replay: later than any Execute.)
        let bringer = match index_slots {
            true if self.be.in_retry_pass() => Bringer::Retry,
            true => Bringer::Execute,
            false => Bringer::List,
        };
        let (mut hits, mut not_view, mut written) = (0u64, 0u64, 0u64);
        // TASKS "Descriptors read at record time": off by default; with the switch, compare the
        // words the PE recorded with what title memory holds when the renderer executes the list.
        // Owner vkback (greenfield/main); reason: decide whether snapshotting differs from the console;
        // remove once the answer is recorded (rule 2, probe).
        static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let check = *CHECK.get_or_init(|| crate::envc!("VKB_DESC_REWRITE_CHECK").is_ok());
        for r in slots {
            if check {
                let mut now = [0u8; 12];
                if peek_small(r.addr, &mut now) {
                    super::DESC_REWRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let w: [u32; 3] = std::array::from_fn(|i| u32::from_le_bytes(now[4 * i..4 * i + 4].try_into().unwrap()));
                    if w != r.words {
                        super::DESC_REWRITES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            let primary = self.slot_cache.primary_index(r.addr);
            if primary.is_none() && r.addr & DEDUPED != 0 {
                // A read the PE side left out (`VICTORY_VKBACK_DEDUPE=check`, address bit 63): not
                // processed (as with the dedupe on), only checked: it must neither change the slot
                // nor touch a depth twin.
                let a = r.addr & !DEDUPED;
                crate::tlcap::slot_read(a);
                self.dedupe_check[0] += 1;
                // (Other words than an Execute's would not be written either, `older_record`.)
                let kept = self.execute_words && self.slot_cache.primary_index(a).is_some_and(|i| self.slot_cache.of_execute(i));
                if !kept && !self.slot_cache.holds(a, r.words) {
                    self.dedupe_check[1] += 1;
                }
                if self.be.twin_relevant(a) {
                    self.dedupe_check[2] += 1;
                }
                continue;
            }
            if bringer == Bringer::List
                && let Some(index) = primary
                && self.slot_cache.of_execute(index)
                && self.slot_cache.primary(index) != r.words
                && self.older_record(index, r)
            {
                self.be.slot_read_at_index(r.addr, index);
                continue;
            }
            let known_index = primary.filter(|_| !tracing);
            let read = self.stale_words.read(&mut self.slot_cache, r, primary, bringer);
            if read == Read::Cached
                && bringer == Bringer::Execute
                && let Some(index) = primary
            {
                self.slot_cache.mark(index, true);
            }
            let unchanged = match read {
                Read::Cached if tracing => true,
                Read::Cached => {
                    hits += 1;
                    match known_index {
                        Some(index) => self.be.slot_read_at_index(r.addr, index),
                        None => self.be.slot_read_at(r.addr),
                    }
                    continue;
                }
                Read::LeftNull => {
                    self.be.retry_dropped(r.addr, "slot of a superseded placed texture read with its old words at the index slots (null until a list reads it)");
                    continue;
                }
                Read::Write { again } => {
                    // Counted: how often the reference's "a draw's read makes it again" happens here.
                    if again {
                        self.be.note("slot of a superseded placed texture read by a list with its old words (written again)", || format!("{:#x}", r.addr));
                    }
                    false
                }
            };
            let resolved = self.table.resolve_ref(r.words);
            if let Some(t) = self.trace.as_mut() {
                use std::io::Write;
                let mut line = format!("    slot {:#x} {:x?} -> {:?}", r.addr, r.words, resolved);
                line.truncate(400);
                let _ = writeln!(t, "{line}");
            }
            // In a list the op reads what is written below, not what the slot showed until now: that part
            // of the read follows the write (a twin's first op was not seen as writing it, twin.rs).
            let after = !index_slots && !unchanged;
            match known_index {
                _ if after => {
                    crate::tlcap::slot_read(r.addr);
                    self.be.slot_read_noted(r.addr);
                }
                Some(index) => self.be.slot_read_at_index(r.addr, index),
                None => self.be.slot_read_at(r.addr),
            }
            if unchanged {
                continue;
            }
            // Cached: slots that resolved, and slots whose words are no view at all (`NotAView`: the tag alone
            // says so, whatever the view table holds, and the write is the same null each time; ~11.5k index slots a
            // present were resolved and nulled again, prison30.md). A slot whose answer depends on the table (stale
            // generation, past the table, bad shape) is tried again. The backend's own writes to a slot uncache it
            // (`forget_slots`), as for views.
            let cache_words = match resolved {
                ResolvedRef::View(v) => {
                    for res in v.resources() {
                        if res != 0 && !self.known.contains(&res) {
                            ensure_obj(&self.objects, &mut self.known, &mut self.created, &mut self.stats, &mut self.be, res, seq);
                        }
                        // TASKS "Destroy order": a list that runs after the GONE event must not read a
                        // slot naming the old object. Count it with the age so a stale record the shader
                        // never samples can be told from a destroy applied ahead of an earlier list.
                        if res != 0
                            && self.objects.get(res, seq).is_none()
                            && let Some(gone) = self.objects.latest(res).and_then(|o| o.gone)
                        {
                            self.stats.destroyed_slot_reads += 1;
                            self.be.note("slot read names a resource destroyed before this list", || {
                                format!("res {res:#x} gone at {gone}, read at {seq} ({} events earlier)", seq.saturating_sub(gone))
                            });
                        }
                    }
                    true
                }
                ResolvedRef::NotAView(_) => {
                    not_view += 1;
                    true
                }
                _ => {
                    not_view += 1;
                    false
                }
            };
            if let Some(index) = primary {
                self.slot_cache.store_primary(index, if cache_words { r.words } else { [0; 3] }, bringer == Bringer::Execute && cache_words);
            } else {
                match (self.slot_cache.other_slot_mut(r.addr), cache_words) {
                    (Some(c), true) => *c = r.words,
                    // `remove`, not a zero store: an odd address's entry goes (zeros would read as a hit).
                    (Some(_), false) => self.slot_cache.remove(r.addr),
                    (None, true) => self.slot_cache.insert_other(r.addr, r.words),
                    (None, false) => {}
                }
            }
            self.be.write_slot_uncounted_at(r.addr, known_index, r.words, resolved);
            if after {
                self.be.slot_shown_read(r.addr);
                if let Some(index) = known_index {
                    self.be.twin_slot_new(index);
                }
            }
            written += 1;
            self.forget_slots();
        }
        self.ev_counts[6] += hits;
        self.ev_counts[7] += not_view;
        if index_slots {
            self.ev_counts[8] += not_view;
        }
        self.be.pf_count_n("be: write_view (descriptor writes; count only)", written);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn execute_words_is_0_or_1() {
        assert_eq!([None, Some("1"), Some("0")].map(super::execute_words), [Ok(true), Ok(true), Ok(false)]);
        for bad in ["", "2", "on", " 1"] {
            assert!(super::execute_words(Some(bad)).is_err(), "{bad:?}");
        }
    }
}
