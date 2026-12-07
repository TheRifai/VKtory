//! The blit ring's bookkeeping: which of the presenter's K blit slots are in flight, in submission
//! order, and which one the next present records into. No Vulkan here: the presenter polls the fences
//! and frees what a slot held (present/slot.rs); this module decides the order, so it is tested without a GPU.
//!
//! Why a ring: the blit runs on the one queue behind its frame's GPU work. With one slot, a frame that
//! reached its present while the previous blit still waited behind the previous frame's work was not
//! shown ("previous blit not done", 92-98 % of all skips in the 2026-12-07 A/B/B/A runs). With K slots it
//! records its own blit and queues it behind its own work. The renderer still never waits: a present that
//! finds every slot in flight is skipped (counted as "previous blit not done"), before it acquires, because
//! an acquired image must be presented and a submitted blit cannot be taken back.
//!
//! Rules:
//! - Slots are used in turn and retired oldest first; retirement stops at the first slot whose fence is not
//!   signalled (the queue runs blits in order, so a later one is rarely done before it, and its resources
//!   are handed on in the order they were shot).
//! - While a present is queued on the submission thread (`Out::queued`), the newest slot is not touched:
//!   that thread still has its fence in `vkQueueSubmit` (an externally synchronized parameter).
//! - `retire_all` (swapchain made again, presenter dropped) runs only after the queue is idle.
//!
//! K = 3 matches the swapchain: 4 images = one on screen plus three in flight; a fourth slot could never
//! get an image.

/// `VKB_BLIT_RING` (ab, default 0): `1` = three blit slots, `0` (and unset) = one, as before the ring
/// (the same code with K = 1). Read once, at the start (`Live::new` through `present::init`); any other
/// value stops the start.
/// Owner: "show every frame" step 2 (docs/learnings/present.md, "The blit ring"). Reason: a finished frame
/// was dropped whenever the single blit slot was still in flight. Removal: one clean cycle after the
/// default becomes 1; then the switch goes and K = 3 stays.
/// With `VKB_AB` naming the switch (abflip.rs, an in-run A/B), [`RING_ON`] slots are made whatever its start
/// value, and [`LIVE`] says how many may be in flight at each present.
pub(crate) fn slots() -> usize {
    static K: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *K.get_or_init(|| {
        let k = parse(crate::envc!("VKB_BLIT_RING").ok()).unwrap_or_else(|e| panic!("{e}"));
        if crate::abflip::names(LIVE.name) { RING_ON } else { k }
    })
}

/// `VKB_BLIT_RING` as a runtime switch, for the in-run A/B (`VKB_AB=<s>,VKB_BLIT_RING`): off = at most one
/// blit in flight, on = up to [`RING_ON`]. Safe to change between two presents: it only caps how many slots
/// [`Ring::free`] hands out; a lower cap lets the slots in flight finish and hands none out until fewer are
/// in flight than the cap (those presents are skipped as "previous blit not done", inside the reader's
/// settle time). Its start value is checked strictly by [`slots`] first. Without `VKB_AB` naming it only
/// the slots made at the start exist (one or three), so a `.toggle` that sets it changes nothing then.
/// Owner, reason, removal: as [`slots`] (it goes with the switch).
pub(crate) static LIVE: umem::switches::Switch = umem::switches::Switch::new("VKB_BLIT_RING", umem::switches::Kind::Flag, 0);

/// Slots that may be in flight now ([`LIVE`]).
pub(crate) fn active() -> usize {
    if LIVE.on() { RING_ON } else { 1 }
}

/// Slots with the ring on.
pub(crate) const RING_ON: usize = 3;

/// The switch's value as a slot count: unset or `0` is 1, `1` is [`RING_ON`]; anything else is an error.
pub(crate) fn parse(v: Option<&str>) -> Result<usize, String> {
    match v {
        None | Some("0") => Ok(1),
        Some("1") => Ok(RING_ON),
        Some(v) => Err(format!("VKB_BLIT_RING={v:?}: must be 0 or 1")),
    }
}

/// The order of K slots: the ones in flight (oldest first) and the next one to record into.
#[derive(Debug)]
pub(super) struct Ring {
    k: usize,
    /// Slots that may be in flight (1..=k; [`Ring::set_active`]).
    active: usize,
    /// Slots handed to the queue whose fence was not seen signalled yet, oldest first.
    in_flight: std::collections::VecDeque<usize>,
    /// The slot the next present records into (free when fewer than K are in flight: slots are used in
    /// turn and retired oldest first, so the in-flight ones are the K before it).
    next: usize,
}

impl Ring {
    pub(super) fn new(k: usize) -> Ring {
        assert!(k >= 1, "a blit ring needs a slot");
        Ring { k, active: k, in_flight: Default::default(), next: 0 }
    }

    /// The number of slots.
    pub(super) fn len(&self) -> usize {
        self.k
    }

    /// Caps the slots in flight at `n` (1..=k) from the next [`Ring::free`] on (the runtime switch, [`active`]).
    pub(super) fn set_active(&mut self, n: usize) {
        self.active = n.clamp(1, self.k);
    }

    /// The slot to record into, or none: as many slots as may be in flight are (the present is skipped,
    /// before its acquire).
    pub(super) fn free(&self) -> Option<usize> {
        (self.in_flight.len() < self.active).then_some(self.next)
    }

    /// Slot `slot` (from [`Ring::free`]) was handed to the submission thread.
    pub(super) fn submitted(&mut self, slot: usize) {
        assert_eq!(Some(slot), self.free(), "blit slot {slot} handed over out of turn: {self:?}");
        self.in_flight.push_back(slot);
        self.next = (slot + 1) % self.k;
    }

    /// Retires the finished slots, oldest first. `done(slot)` polls its fence and, when it is signalled,
    /// frees what the slot held and returns true; the walk stops at the first false or error. While
    /// `queued` (a present still on the submission thread) the newest slot is not polled. Returns the
    /// number retired.
    pub(super) fn retire<E>(&mut self, queued: bool, mut done: impl FnMut(usize) -> Result<bool, E>) -> Result<usize, E> {
        let mut n = 0;
        let pollable = self.in_flight.len() - usize::from(queued && !self.in_flight.is_empty());
        while n < pollable {
            let slot = self.in_flight[0];
            if !done(slot)? {
                break;
            }
            self.in_flight.pop_front();
            n += 1;
        }
        Ok(n)
    }

    /// Every slot in flight, oldest first, now free (the queue is idle: swapchain made again, presenter
    /// dropped). The caller frees what each held, in this order.
    pub(super) fn retire_all(&mut self) -> Vec<usize> {
        self.in_flight.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_parsing_is_strict() {
        assert_eq!(parse(None), Ok(1));
        assert_eq!(parse(Some("0")), Ok(1));
        assert_eq!(parse(Some("1")), Ok(RING_ON));
        for bad in ["", "2", "3", "on", " 1", "1 "] {
            assert!(parse(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_lower_cap_waits_for_the_slots_in_flight() {
        let mut r = Ring::new(RING_ON);
        submit(&mut r);
        submit(&mut r);
        r.set_active(1);
        assert_eq!(r.free(), None, "two in flight, one allowed");
        assert_eq!(r.retire(false, |_| Ok::<bool, ()>(true)), Ok(2));
        assert_eq!(r.free(), Some(2), "slots are still used in turn");
        submit(&mut r);
        assert_eq!(r.free(), None);
        r.set_active(9);
        assert_eq!(r.free(), Some(0), "the cap is at most the slots made");
        r.set_active(0);
        assert_eq!(r.active, 1);
    }

    /// Hands out the free slot and submits it.
    fn submit(r: &mut Ring) -> usize {
        let s = r.free().expect("a free slot");
        r.submitted(s);
        s
    }

    #[test]
    fn one_slot_behaves_as_before_the_ring() {
        let mut r = Ring::new(1);
        assert_eq!(r.len(), 1);
        assert_eq!(submit(&mut r), 0);
        // Its fence not signalled: the next present finds no slot (a skip).
        assert_eq!(r.retire(false, |_| Ok::<_, ()>(false)), Ok(0));
        assert_eq!(r.free(), None);
        assert_eq!(r.retire(false, |_| Ok::<_, ()>(true)), Ok(1));
        assert_eq!(submit(&mut r), 0);
    }

    #[test]
    fn three_slots_cycle_in_turn() {
        let mut r = Ring::new(RING_ON);
        let mut used = vec![];
        for _ in 0..7 {
            used.push(submit(&mut r));
            // Each blit done before the next present.
            assert_eq!(r.retire(false, |_| Ok::<_, ()>(true)), Ok(1));
        }
        assert_eq!(used, [0, 1, 2, 0, 1, 2, 0]);
    }

    #[test]
    fn a_full_ring_never_hands_out_a_slot_in_flight() {
        let mut r = Ring::new(RING_ON);
        let first: Vec<usize> = (0..3).map(|_| submit(&mut r)).collect();
        assert_eq!(first, [0, 1, 2]);
        assert_eq!(r.free(), None);
        // Only the oldest is done: only it comes free, and it is the one handed out next.
        let mut fences = [true, false, false];
        assert_eq!(r.retire(false, |s| Ok::<_, ()>(fences[s])), Ok(1));
        assert_eq!(r.free(), Some(0));
        assert_eq!(submit(&mut r), 0);
        assert_eq!(r.free(), None);
        // A later slot done before the oldest is not retired around it.
        fences = [false, false, true];
        assert_eq!(r.retire(false, |s| Ok::<_, ()>(fences[s])), Ok(0));
        assert_eq!(r.free(), None);
    }

    #[test]
    fn retirement_is_oldest_first_and_stops_at_the_first_unfinished() {
        let mut r = Ring::new(RING_ON);
        for _ in 0..3 {
            submit(&mut r);
        }
        // Slots 0 and 1 signalled together, 2 not yet.
        let fences = [true, true, false];
        let mut seen = vec![];
        let n = r.retire(false, |s| {
            seen.push(s);
            Ok::<_, ()>(fences[s])
        });
        assert_eq!(n, Ok(2));
        assert_eq!(seen, [0, 1, 2]);
        // The next ones go round from the slot after the newest.
        assert_eq!(submit(&mut r), 0);
        assert_eq!(submit(&mut r), 1);
        // All three signalled together, oldest (2) first.
        let mut seen = vec![];
        assert_eq!(
            r.retire(false, |s| {
                seen.push(s);
                Ok::<_, ()>(true)
            }),
            Ok(3)
        );
        assert_eq!(seen, [2, 0, 1]);
    }

    #[test]
    fn the_newest_slot_is_left_alone_while_its_present_is_queued() {
        let mut r = Ring::new(RING_ON);
        submit(&mut r);
        // Only one in flight and it is queued: not polled at all.
        assert_eq!(r.retire(true, |_| -> Result<bool, ()> { panic!("polled the queued slot") }), Ok(0));
        submit(&mut r);
        let mut seen = vec![];
        assert_eq!(
            r.retire(true, |s| {
                seen.push(s);
                Ok::<_, ()>(true)
            }),
            Ok(1)
        );
        assert_eq!(seen, [0]);
        // Its present ran: now it is polled.
        assert_eq!(r.retire(false, |_| Ok::<_, ()>(true)), Ok(1));
        assert_eq!(r.free(), Some(2));
    }

    #[test]
    fn a_fence_error_stops_the_walk_and_keeps_the_slot() {
        let mut r = Ring::new(RING_ON);
        submit(&mut r);
        submit(&mut r);
        assert_eq!(r.retire(false, |_| Err("device lost")), Err("device lost"));
        assert_eq!(r.retire_all(), [0, 1]);
    }

    #[test]
    fn retire_all_frees_every_slot_oldest_first() {
        let mut r = Ring::new(RING_ON);
        for _ in 0..3 {
            submit(&mut r);
        }
        assert_eq!(r.retire(false, |s| Ok::<_, ()>(s == 0)), Ok(1));
        submit(&mut r);
        assert_eq!(r.retire_all(), [1, 2, 0]);
        assert_eq!(r.retire_all(), Vec::<usize>::new());
        // Every slot free: the ring goes on in turn from where it was.
        assert_eq!(r.free(), Some(1));
        assert_eq!((0..3).map(|_| submit(&mut r)).collect::<Vec<_>>(), [1, 2, 0]);
    }

    #[test]
    fn a_present_not_recorded_leaves_its_slot_free() {
        // Abort cleanup: a slot taken from `free` whose recording failed is never `submitted`; the ring
        // is unchanged (the presenter is dropped then, and `retire_all` frees only what was handed over).
        let mut r = Ring::new(RING_ON);
        submit(&mut r);
        let taken = r.free();
        assert_eq!(taken, Some(1));
        assert_eq!(r.free(), taken);
        assert_eq!(r.retire_all(), [0]);
        assert_eq!(r.free(), Some(1));
    }
}
