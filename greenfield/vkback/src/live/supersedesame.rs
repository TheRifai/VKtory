//! What `VICTORY_VIEW_CLEAN` (victory-gpu `descriptor/clean.rs`) changes about a supersede: the same title calls, named
//! with and without the junk in their descriptions, through a real backend; which texture each slot shows after each step.
//! No arm has title memory by address: one device at a time gets umem's title window (disroot issue #135), and a backend made
//! before the arms keeps it ([`both_kinds`]). What a slot shows is decided without it.
//! Run with `--ignored supersedesame --test-threads=1`.

use super::*;
use super::twinslots::HEAP;
use crate::viewdesc::clean;
use frame::views::{Shape, VIEW_TAG};

/// Where the title puts its textures, one after the other. Not mapped: their contents do not matter here.
const PLACE: u64 = 0x5_0000_0000;
/// The widths of the old texture and of the one that takes its memory: told apart by them below.
const OLD: u32 = 64;
const NEW: u32 = 128;
/// What the old texture's two slots and the new one's show.
type Shown = [Option<u32>; 3];

/// The title side: each view it makes has new junk where its description has no field.
struct Title {
    live: Live,
    seq: u64,
    junk: u32,
    clean: bool,
    flags: u32,
}

impl Title {
    fn new(clean: bool, flags: u32) -> Title {
        let live = twinslots::setup();
        let window = live.be.tm.as_ref().and_then(|t| t.m.title_window());
        assert!(window.is_none(), "this arm has the title window, the other cannot have it too");
        Title { live, seq: 1, junk: 0xdead_0000, clean, flags }
    }

    /// A placed shader view of the texture of this width, made by the title now: what victory-gpu's `placed_view`,
    /// `shape_of` and `placed_words` write into the slot, the shape sent ahead.
    fn view(&mut self, slot: u64, width: u32) -> SlotRead {
        self.junk += 1;
        // RGBA8, one level, in the console's default tiling.
        let resource = [3, 0, 0, 0, width, 0, 64, 1 << 16 | 1, 28, 1, 0, 0, self.flags, 0];
        let mut desc = [self.junk; 16];
        (desc[0], desc[1], desc[2]) = (28, 4, 0x1688);
        desc[4..8].copy_from_slice(&[0, 1, 0, 0]);
        (desc[10], desc[11]) = (PLACE as u32, (PLACE >> 32) as u32);
        if self.clean {
            desc = clean::view_words(false, resource[0], &desc);
        }
        let mut rest = [0; 14];
        rest[..10].copy_from_slice(&desc[..10]);
        rest[10..].copy_from_slice(&desc[12..]);
        let shape: Shape = (false, resource, rest);
        let shapes = &mut self.live.table.shapes;
        let number = shapes.iter().position(|s| *s == shape).unwrap_or_else(|| {
            shapes.push(shape);
            shapes.len() - 1
        });
        let payload = (number as u64) << 40 | PLACE;
        SlotRead { addr: HEAP + slot * 32, words: [VIEW_TAG, payload as u32, 2 << 30 | (payload >> 32) as u32] }
    }

    /// One Execute: the heap's changed slots, then a list with a draw that reads `table`. The GPU is done with it at the end,
    /// so no slot is held back for a new image.
    fn execute(&mut self, changed: &[SlotRead], table: &[SlotRead]) -> Shown {
        const LIST: u64 = 0x6100_0000;
        self.seq += 1;
        self.live.be.index_slots_begin();
        self.live.slot_reads(changed, self.seq);
        assert!(self.live.retry_slot_reads().is_empty(), "a slot is held back");
        self.live.be.index_slots_end();
        self.live.be.begin_list(LIST, 1, 0);
        self.live.slot_reads(table, self.seq);
        self.live.be.end_list(LIST);
        self.live.be.submit(0x6200_0000, &[LIST]);
        self.live.be.wait_gpu();
        let be = &self.live.be;
        // 0: the slot names no image. One that names an image that is gone was not nulled: a fault, not a blank slot.
        [5, 6, 7].map(|slot| be.slot_img.get(slot).filter(|id| **id != 0).map(|id| {
            let (_, resource) = be.placed_keys.get(id).expect("the slot still names a texture that is gone");
            resource[4]
        }))
    }
}

/// How the old texture's first slot comes again after the supersede.
#[derive(Clone, Copy, Debug)]
enum Again {
    Not,
    /// The same record, among the heap's changes.
    SameRecord,
    /// The title made the same view anew, among the heap's changes.
    MadeAnew,
    /// The title made the same view anew, and a draw's table reads it.
    MadeAnewInAList,
}

/// What the slots show after the old texture's two views, after the new texture's view, and after the old one came again.
fn history(clean: bool, flags: u32, again: Again) -> [Shown; 3] {
    let mut t = Title::new(clean, flags);
    let old = [t.view(5, OLD), t.view(6, OLD)];
    assert_eq!(old[0].words == old[1].words, clean, "only junk tells the two views apart");
    let before = t.execute(&old, &[]);
    let new = t.view(7, NEW);
    let superseded = t.execute(&[new], &[]);
    let last = match again {
        Again::Not => t.execute(&[], &[]),
        Again::SameRecord => t.execute(&[old[0]], &[]),
        Again::MadeAnew => {
            let r = t.view(5, OLD);
            t.execute(&[r], &[])
        }
        Again::MadeAnewInAList => {
            let r = t.view(5, OLD);
            t.execute(&[], &[r])
        }
    };
    drop(t);
    assert_eq!(before, [Some(OLD), Some(OLD), None], "clean {clean} flags {flags}: both views show the old texture");
    [before, superseded, last]
}

/// The same history with the switch on and off.
fn arms(again: Again, flags: u32) -> [[Shown; 3]; 2] {
    let [on, off] = [true, false].map(|clean| history(clean, flags, again));
    println!("{again:?} flags {flags}: on {on:?} off {off:?}");
    [on, off]
}

/// For a texture filled from title memory and one the GPU writes. Both are run before either is judged.
fn both_kinds(again: Again) -> [(u32, [[Shown; 3]; 2]); 2] {
    // Keeps the title window, so that no arm has it. One for all tests of the process: the arms free their backends.
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| std::mem::forget(twinslots::setup()));
    [0, 4].map(|flags| (flags, arms(again, flags)))
}

fn same_with_and_without(again: Again, last: Shown) {
    for (flags, [on, off]) in both_kinds(again) {
        assert_eq!(on[1..], [[None, None, Some(NEW)], last], "{again:?} flags {flags}: the supersede, and the record after it");
        assert_eq!(on, off, "{again:?} flags {flags}: cleaned against not");
    }
}

#[test]
#[ignore = "needs the GPU"]
fn a_supersede_nulls_the_same_slots() {
    same_with_and_without(Again::Not, [None, None, Some(NEW)]);
}

#[test]
#[ignore = "needs the GPU"]
fn the_same_record_again_does_the_same() {
    same_with_and_without(Again::SameRecord, [None, None, Some(NEW)]);
}

#[test]
#[ignore = "needs the GPU"]
fn a_view_made_anew_that_a_draw_reads_does_the_same() {
    same_with_and_without(Again::MadeAnewInAList, [Some(OLD), None, None]);
}

/// The known difference. Cleaned, the record's words are the old ones again, so its slot waits for a draw's read and the new
/// texture stays; with junk they are other words, so the old texture is made again at once and the new one goes. Neither is
/// the console, which shows both: changing either line is a decision, not a repair (disroot issue #138).
#[test]
#[ignore = "needs the GPU"]
fn a_view_made_anew_among_the_heaps_changes_differs() {
    for (flags, [on, off]) in both_kinds(Again::MadeAnew) {
        assert_eq!(on[..2], off[..2], "flags {flags}: up to the supersede");
        assert_eq!(on[2], [None, None, Some(NEW)], "flags {flags}: cleaned");
        assert_eq!(off[2], [Some(OLD), None, None], "flags {flags}: not cleaned");
    }
}
