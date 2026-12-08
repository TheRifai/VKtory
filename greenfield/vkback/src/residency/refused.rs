//! Slots refused for want of room (past both lines, `srclife::Place::None`), written null, and written again from
//! title memory when room comes back.
//!
//! A refused slot keeps its words in Live's slot cache, so neither an index-slot read nor a draw's read of the same
//! words writes it again; only a retry (`retry_slots`, uncached) does. Room can come back on either line: on a crowded
//! desktop the card's line may stay past for the whole session while GTT has room again. So, once per present, when
//! either line is more than 2 % (of the VRAM budget, the sweep's band) under, up to 32 refused slots are retried; a
//! retried slot refused again in its present pauses the retries for 30 presents.

use std::collections::HashSet;

/// Slots retried per present at most.
pub(crate) const PER_PRESENT: usize = 32;
/// Presents without retries after a retried slot was refused again.
pub(crate) const COOLDOWN: u64 = 30;

/// Whether refused slots may be retried: either line more than `2 * pct` under (the band where the let-go sweep is at
/// rest, `let_go_from`; retried textures are named and cannot be swept, so they must not fill that band).
pub(crate) fn retry_open(ov: i64, og: i64, pct: i64) -> bool {
    ov < -2 * pct || og < -2 * pct
}

#[derive(Default)]
pub(crate) struct Refused {
    /// Refused slots not written since (pending).
    slots: HashSet<u64>,
    /// The slots retried at the present `asked`.
    batch: Vec<u64>,
    /// The present of the last drain check (none before the first).
    asked: Option<u64>,
    /// No retries before this present (cooldown).
    wait_until: u64,
    /// Slots retried, and retried slots refused again in their present (counters).
    pub(crate) retried: u64,
    pub(crate) again: u64,
}

impl Refused {
    /// Nothing pending and no batch this present (a written slot then needs no `done`).
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty() && self.batch.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Slot `addr` was refused at present `frame`. One retried at this present starts the cooldown, once per slot.
    pub(crate) fn refused(&mut self, addr: u64, frame: u64) {
        if self.asked == Some(frame) && self.take_from_batch(addr) {
            self.again += 1;
            self.wait_until = frame + COOLDOWN;
        }
        self.slots.insert(addr);
    }

    /// Slot `addr` was written otherwise (or its retry dropped): no longer pending, nor in this present's batch.
    pub(crate) fn done(&mut self, addr: u64) {
        if !self.slots.is_empty() {
            self.slots.remove(&addr);
        }
        self.take_from_batch(addr);
    }

    /// Takes `addr` out of this present's batch; whether it was there.
    fn take_from_batch(&mut self, addr: u64) -> bool {
        let at = self.batch.iter().position(|&a| a == addr);
        if let Some(i) = at {
            self.batch.swap_remove(i);
        }
        at.is_some()
    }

    /// Whether to ask the lines at present `frame`: the first ask of the present (which ends the last batch),
    /// something pending, no cooldown.
    pub(crate) fn due(&mut self, frame: u64) -> bool {
        if self.asked == Some(frame) {
            return false;
        }
        self.asked = Some(frame);
        self.batch.clear();
        !self.slots.is_empty() && frame >= self.wait_until
    }

    /// Up to `PER_PRESENT` pending slots, taken out (the batch of this present).
    pub(crate) fn take(&mut self) -> Vec<u64> {
        let got: Vec<u64> = self.slots.iter().copied().take(PER_PRESENT).collect();
        for a in &got {
            self.slots.remove(a);
        }
        self.batch.clone_from(&got);
        self.retried += got.len() as u64;
        got
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PCT: i64 = 107 << 20;

    #[test]
    fn open_only_past_the_sweep_band_of_either_line() {
        // Both lines inside the band (or over): closed.
        assert!(!retry_open(-PCT, -PCT, PCT));
        assert!(!retry_open(5 * PCT, -2 * PCT, PCT));
        // VRAM over, GTT under by more than 2 %: open.
        assert!(retry_open(30 * PCT, -2 * PCT - 1, PCT));
        // VRAM under by more than 2 %: open.
        assert!(retry_open(-3 * PCT, 10 * PCT, PCT));
    }

    #[test]
    fn at_most_32_a_present_and_one_ask_a_present() {
        let mut r = Refused::default();
        for a in 0..100 {
            r.refused(a, 1);
        }
        assert!(r.due(2));
        assert_eq!(r.take().len(), 32);
        assert!(!r.due(2), "a second ask in the same present");
        assert!(r.due(3));
        assert_eq!(r.take().len(), 32);
        assert_eq!((r.len(), r.retried), (36, 64));
    }

    #[test]
    fn a_retried_slot_refused_again_pauses_30_presents() {
        let mut r = Refused::default();
        for a in 0..40 {
            r.refused(a, 1);
        }
        assert!(r.due(5));
        let b = r.take();
        r.refused(b[0], 5);
        assert_eq!(r.again, 1);
        assert_eq!(r.len(), 40 - 32 + 1, "kept pending");
        for f in 6..35 {
            assert!(!r.due(f), "cooling down at {f}");
        }
        assert!(r.due(35));
    }

    #[test]
    fn a_refusal_outside_the_batch_starts_no_cooldown() {
        let mut r = Refused::default();
        r.refused(1, 1);
        assert!(r.due(2));
        r.take();
        r.refused(99, 2);
        // The batch slot refused at a later present is an ordinary refusal too.
        r.refused(1, 3);
        assert_eq!(r.again, 0);
        assert!(r.due(3));
    }

    #[test]
    fn a_batch_slot_written_then_refused_or_refused_twice_counts_no_more_than_once() {
        let mut r = Refused::default();
        for a in 0..4 {
            r.refused(a, 0);
        }
        assert!(r.due(0), "the first present asks too");
        let b = r.take();
        // Written by its retry, then refused by a later read in the same present: an ordinary refusal.
        r.done(b[0]);
        r.refused(b[0], 0);
        assert_eq!(r.again, 0);
        // Refused twice in its present: one re-refusal.
        r.refused(b[1], 0);
        r.refused(b[1], 0);
        assert_eq!(r.again, 1);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn the_whole_pending_set_retried_keeps_the_batch_until_the_next_present() {
        let mut r = Refused::default();
        r.refused(5, 1);
        assert!(r.due(2));
        assert_eq!(r.take(), vec![5]);
        assert!(!r.is_empty(), "the batch still needs done() for a written slot");
        r.done(5);
        r.refused(5, 2);
        assert_eq!(r.again, 0, "written, then refused: not a re-refusal");
        assert!(!r.due(2));
        assert!(r.due(3));
        r.take();
        assert!(!r.due(4), "nothing pending");
        assert!(r.is_empty(), "the next present's ask ended the batch");
    }

    #[test]
    fn a_written_or_dropped_slot_is_no_longer_pending() {
        let mut r = Refused::default();
        r.refused(7, 1);
        r.refused(8, 1);
        r.done(7);
        assert_eq!(r.len(), 1);
        r.done(8);
        assert!(r.is_empty());
        assert!(!r.due(2), "nothing pending: no ask of the lines");
    }
}
