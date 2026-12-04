//! What submitted work keeps alive, and freeing it once the timeline passes it: command buffers,
//! temporary buffers, ring pieces, unaligned-view homes and retired images (`retire`), and the
//! tags of an Execute's open lists (`OpenLists`).
//!
//! The tag rule: a resource that work recorded now may use is tagged `serial + 1`, the serial the
//! next submission signals (`bump_serial`). An Execute records all its lists before `submit` sends
//! them, but a setup flush (`flush_setup`) may come in the middle (memory of its own, a fresh
//! arena block, a full fill or upload ring, a full setup job) and takes that serial for the setup
//! batch alone. The lists then go out one serial later. So while lists are open, every bump moves
//! the tags equal to the old `serial + 1` to the new one (`move_list_tags`): what the lists' commands
//! name lives until the lists' own batch is done. The same as umem's `reader_reserve` at every bump
//! (submit.rs `bump_serial`), which keeps chunk memory for the same lists.
//!
//! Moved out of lib.rs with the open-list tags (setup-flush serial fix, rule 4).

use crate::VulkanBackend;

/// The open lists of the Execute being recorded (`begin_list` to `submit`), and the check that what
/// they name is not freed before they run.
#[derive(Default)]
pub(crate) struct OpenLists {
    /// `serial + 1` when the Execute's first list began: the lowest tag its commands may rely on.
    /// Stays put through setup flushes (the moved tags only grow), so the check below is independent
    /// of the move. `None`: no list open.
    floor: Option<u64>,
    /// Setup batches sent while lists were open: their own temporary buffers go with them.
    setup: Vec<u64>,
    /// Setup flushes while lists were open (the bumps that moved tags).
    pub(crate) flushes: u64,
    /// Tags moved to the lists' new serial.
    pub(crate) moved: u64,
    /// Objects the open lists may name freed before the lists were submitted (images, views,
    /// unaligned-view homes, list temporaries). Must read 0.
    pub(crate) early: u64,
    /// Tests only: a setup flush moves no tags (the bug), to show on the real path that `early`
    /// catches it (live/twinslots.rs). Not in any other build.
    #[cfg(test)]
    pub(crate) no_move: bool,
}

impl OpenLists {
    /// A list begins at timeline serial `serial` (nothing submitted for it yet).
    pub(crate) fn begin(&mut self, serial: u64) {
        if self.floor.is_none() {
            self.floor = Some(serial + 1);
        }
    }

    /// The Execute's lists left for the queue (or were dropped with the device).
    pub(crate) fn end(&mut self) {
        self.floor = None;
        self.setup.clear();
    }

    pub(crate) fn is_open(&self) -> bool {
        self.floor.is_some()
    }

    /// A setup batch went out at `serial` while lists were open.
    pub(crate) fn setup_sent(&mut self, serial: u64) {
        if self.is_open() {
            self.setup.push(serial);
        }
    }

    /// Freeing an object tagged `tag` now is early: lists are open and the tag is one they may rely
    /// on. `temp`: a temporary buffer, which may be a setup batch's own (freed with it, correctly).
    pub(crate) fn is_early(&self, tag: u64, temp: bool) -> bool {
        self.floor.is_some_and(|f| tag >= f) && !(temp && self.setup.contains(&tag))
    }

    /// Counts the frees of `tags` that are early (`is_early`). Nothing to do with no list open.
    pub(crate) fn count_early(&mut self, tags: impl Iterator<Item = u64>, temp: bool) {
        if !self.is_open() {
            return;
        }
        let n = tags.filter(|&t| self.is_early(t, temp)).count() as u64;
        self.early += n;
    }

    /// The stats line's part.
    pub(crate) fn report(&self) -> String {
        format!("setup flushes inside an Execute {} (tags moved to the lists' serial {}), objects freed while open lists named them {}", self.flushes, self.moved, self.early)
    }
}

/// Sets every tag equal to `from` to `to`; returns how many.
pub(crate) fn move_tag<'a>(tags: impl Iterator<Item = &'a mut u64>, from: u64, to: u64) -> u64 {
    let mut n = 0;
    for t in tags {
        if *t == from {
            *t = to;
            n += 1;
        }
    }
    n
}

impl VulkanBackend {
    /// Before a bump of the serial while lists are open (`bump_serial`): what is tagged with the
    /// serial the bump hands to the setup batch goes with the serial after it, which the lists will
    /// have at the earliest. Every list that frees by `serial + 1` tags: retired images and views
    /// (`retire_image`, `show_image`), temporary buffers of list work (`inflight_temps`: plane copies,
    /// twin buffers, texback jobs), unaligned-view homes (`exact`) and tlcap's readbacks. Not moved:
    /// the fill, run and upload rings and the fill clock, whose pieces only setup work reads (it goes
    /// with the batch the bump makes), and arena blocks' `ready`, which any later submission meets.
    pub(crate) fn move_list_tags(&mut self) {
        if !self.open.is_open() {
            return;
        }
        self.open.flushes += 1;
        #[cfg(test)]
        if self.open.no_move {
            return;
        }
        let (from, to) = (self.serial + 1, self.serial + 2);
        let mut n = move_tag(self.retired.iter_mut().map(|r| &mut r.0), from, to);
        n += move_tag(self.inflight_temps.iter_mut().map(|t| &mut t.0), from, to);
        n += move_tag(self.exact.later_tags(), from, to);
        n += crate::tlcap::move_tags(from, to);
        self.open.moved += n;
    }

    /// Frees command buffers, temporaries and objects of finished batches.
    pub(crate) fn retire(&mut self) {
        // SAFETY: `timeline` is the backend's own timeline semaphore, alive as long as the device.
        let done = unsafe { self.d.dev.get_semaphore_counter_value(self.timeline) }.unwrap_or(0);
        self.stage_retire(done);
        self.lat_collect(done);
        self.fill_clock_collect(done);
        let mut keep = vec![];
        for (s, cbs) in std::mem::take(&mut self.inflight) {
            if s <= done {
                // Taped ones are the recording threads' (they reuse them, tape.rs). Setup buffers are
                // kept for the next setup work (cbpool.rs).
                self.vk.ledger.free(&self.d.dev, self.d.pool, &cbs, done);
            } else {
                keep.push((s, cbs));
            }
        }
        self.inflight = keep;
        self.cb_notes();
        self.trim_pool();
        let mut keep = vec![];
        for (s, bufs) in std::mem::take(&mut self.inflight_temps) {
            if s <= done {
                self.open.count_early(std::iter::once(s), true);
                for b in bufs {
                    self.d.free_buf(b);
                }
            } else {
                keep.push((s, bufs));
            }
        }
        self.inflight_temps = keep;
        if let Some((_, r)) = self.fill_ring.as_mut() {
            r.retire(done);
        }
        if self.open.is_open() {
            self.open.count_early(self.exact.passed(done), false);
        }
        self.exact.retire(done);
        if let Some((_, r)) = self.run_ring.as_mut() {
            r.retire(done);
        }
        if let Some((_, r)) = self.upload_ring.as_mut() {
            r.retire(done);
        }
        if self.retired.iter().any(|r| r.0 <= done) {
            // In place, so the list keeps its capacity: a partition into two new Vecs was a fresh
            // allocation per retire, 10 % of the renderer's minor faults (streaming.md, hand-off 4).
            let passed: Vec<_> = self.retired.extract_if(.., |r| r.0 <= done).collect();
            self.open.count_early(passed.iter().map(|r| r.0), false);
            for (_, views, img) in passed {
                // SAFETY: the timeline passed each object's tag, so no submitted batch uses it; open
                // lists' tags were moved past this serial by `move_list_tags`; each handle was taken out
                // of `retired` above and is destroyed once.
                unsafe {
                    for v in views {
                        self.d.dev.destroy_image_view(v, None);
                    }
                    if let Some(i) = img {
                        self.d.dev.destroy_image(i.image, None);
                        self.d.dev.free_memory(i.mem, None);
                        if let Some(p) = self.arena_of.remove(&i.image) {
                            self.arena.free(p);
                        }
                        self.life.image_freed(i.image);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The F1 sequence on the bookkeeping alone: a list retires an object at serial S (tag S+1), a
    /// setup flush takes S+1, the GPU passes S+1. Moved, the object outlives the setup batch and is
    /// freed with the lists' batch; the check counts nothing.
    #[test]
    fn a_setup_flush_moves_the_open_lists_tags() {
        let mut open = OpenLists::default();
        let mut serial = 10u64;
        open.begin(serial);
        let mut tags = vec![serial + 1, serial + 1, serial];
        // The flush's bump (`bump_serial` -> `move_list_tags`), then the setup batch at serial 11.
        assert_eq!(move_tag(tags.iter_mut(), serial + 1, serial + 2), 2);
        serial += 1;
        open.setup_sent(serial);
        assert_eq!(tags, vec![12, 12, 10]);
        // The GPU passed the setup batch (done = 11): only the older object is free.
        let done = serial;
        let freed: Vec<u64> = tags.iter().copied().filter(|&t| t <= done).collect();
        open.count_early(freed.into_iter(), false);
        assert_eq!(open.early, 0);
        // A second flush in the same Execute moves them again.
        assert_eq!(move_tag(tags.iter_mut(), serial + 1, serial + 2), 2);
        assert_eq!(tags, vec![13, 13, 10]);
        // The lists go out at 13; afterwards nothing is open.
        open.end();
        assert!(!open.is_open());
        open.count_early([13u64].into_iter(), false);
        assert_eq!(open.early, 0);
    }

    /// Without the move (the bug), freeing the S+1 object once the setup batch is done counts.
    #[test]
    fn freeing_an_unmoved_tag_while_lists_are_open_counts() {
        let mut open = OpenLists::default();
        open.begin(10);
        open.setup_sent(11);
        open.count_early([11u64].into_iter(), false);
        assert_eq!(open.early, 1);
        // A setup batch's own temporaries are freed with it: not early.
        open.count_early([11u64].into_iter(), true);
        assert_eq!(open.early, 1);
        // Tags from before the Execute's first list are not the lists'.
        open.count_early([10u64].into_iter(), false);
        assert_eq!(open.early, 1);
    }

    #[test]
    fn the_floor_stays_at_the_first_list() {
        let mut open = OpenLists::default();
        open.begin(10);
        open.begin(11);
        assert!(open.is_early(11, false));
        assert!(!open.is_early(10, false));
        open.end();
        assert!(!open.is_early(11, false));
        // No list open: a setup batch is not remembered.
        open.setup_sent(12);
        open.begin(12);
        assert!(open.is_early(13, true));
    }
}
