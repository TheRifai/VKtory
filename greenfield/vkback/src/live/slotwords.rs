//! Whose words a heap slot shows: an Execute's index slots bring title memory as of that Execute, a list's record of
//! the slot was read before. Without the title: a real backend, Executes as the event stream brings them
//! (`Live::call_inner`), textures placed in real memory. Run with `--ignored slotwords --test-threads=1`.

use super::slots::OlderRecords;
use super::twinslots::setup;
use super::*;
use ash::vk;
use frame::objects::Object;
use frame::views::{VIEW_TAG, View};
use std::mem::ManuallyDrop;
use vicrec::event::Entry;

const QUEUE: u64 = 0x6200_0000;
const OTHER_QUEUE: u64 = 0x6200_1000;
const LISTS: [u64; 3] = [0x6100_0000, 0x6100_1000, 0x6100_2000];
const FENCE: u64 = 0x6300_0000;
const SLOTS: u32 = 1024;
/// The heap of [`Bench`] among the backend's.
const HEAP_ID: u64 = 1;

type Words = [u32; 3];
type List = Arc<Vec<Rec>>;

/// A cleared record: no view at all.
const EMPTY: Words = [0; 3];
/// A view record whose entry the view table does not have (yet).
const PAST_THE_TABLE: Words = [VIEW_TAG, 1 << 20, 1];

/// A placed view whose shape the view table does not have.
const NO_SHAPE: Words = [VIEW_TAG, 0, 2 << 30 | 0x3fff_ffff];

/// Memory of the test's own, as title memory: zeroed, aligned to 64 KiB, never freed.
fn memory(len: usize) -> u64 {
    let layout = std::alloc::Layout::from_size_align(len, 1 << 16).expect("layout");
    // SAFETY: a layout of non-zero size.
    let p = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!p.is_null());
    p as u64
}

struct Bench {
    /// Dropped with the bench, but not on a panic: a red test must leave the other tests to run.
    live: ManuallyDrop<Live>,
    heap: u64,
    seq: u64,
    /// Views of two textures, each with memory of its own, and slots that show them throughout.
    c: Words,
    d: Words,
    c_slot: u32,
    d_slot: u32,
    /// The title's null: a view record that names no resource (`vVIE 4 1` at the recorded sun losses).
    none: Words,
}

/// What a slot shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shown {
    Nothing,
    C,
    D,
    Other,
}

impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.settle();
            // SAFETY: nothing uses the bench after its drop.
            unsafe { ManuallyDrop::drop(&mut self.live) };
        }
    }
}

impl Bench {
    fn new() -> Bench {
        let mut live = setup();
        let heap = memory(SLOTS as usize * 32);
        live.be.heaps.insert(HEAP_ID, crate::Heap { kind: 0, start: heap, count: SLOTS, made: 1, synced: true });
        live.be.rebuild_view_heaps();
        let meta: Arc<Mutex<HashMap<u64, ResMeta>>> = Default::default();
        live.be.set_texture_provider(Box::new(move |k| provide(&meta, k)));
        let mut object = |id: u64, kind: Kind| {
            live.objects.by_id.insert(id, vec![Object { id, kind, entry: None, created: 0, gone: None, in_window: false, addresses: vec![] }]);
        };
        for list in LISTS {
            object(list, Kind::List { kind: 0, extended: false });
        }
        for queue in [QUEUE, OTHER_QUEUE] {
            object(queue, Kind::Queue { desc_type: 0, extended: false });
        }
        let mut t = Bench { live: ManuallyDrop::new(live), heap, seq: 2, c: EMPTY, d: EMPTY, c_slot: 1000, d_slot: 1001, none: EMPTY };
        (t.c, t.d) = (t.texture(64, memory(1 << 18)), t.texture(64, memory(1 << 18)));
        t.none = t.entry(View::Shader { resource: 0, desc: Some([0, 1, 0x1688, 0, 0, 0, 0, 0, 0, 0]) });
        t.execute(&[(t.c_slot, t.c), (t.d_slot, t.d)], &[]);
        // (The setup work ran: a slot of a new image is no longer held back, `hold_new`.)
        t.execute(&[], &[]);
        assert_eq!((t.shows(t.c_slot), t.shows(t.d_slot)), (Shown::C, Shown::D));
        assert_ne!(t.image(t.c_slot), t.image(t.d_slot));
        t
    }

    /// A second view heap, smaller than the bench's: its start.
    fn second_heap(&mut self) -> u64 {
        let start = memory(64 * 32);
        self.live.be.heaps.insert(HEAP_ID + 1, crate::Heap { kind: 0, start, count: 64, made: 2, synced: true });
        self.live.be.rebuild_view_heaps();
        start
    }

    fn entry(&mut self, view: View) -> Words {
        self.live.table.entries.push((view, 1));
        [VIEW_TAG, self.live.table.entries.len() as u32 - 1, 1]
    }

    /// A shader view of a `size` x `size` RGBA8 texture placed at `address`.
    fn texture(&mut self, size: u32, address: u64) -> Words {
        // D3D12_RESOURCE_DESC: Texture2D, one level, DXGI_FORMAT_R8G8B8A8_UNORM.
        let resource = [3, 0, 0, 0, size, 0, size, (1 << 16) | 1, 28, 1, 0, 0, 0, 0];
        // The view: Texture2D, the default mapping, one level; words 10 and 11 the address.
        let desc = [28, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
        self.entry(View::Placed { unordered: false, resource, desc })
    }

    fn at(&self, slot: u32) -> u64 {
        self.heap + u64::from(slot) * 32
    }

    /// A closed list with one call for each of `reads`: the slot its table names, and the words it read there when
    /// it was recorded.
    fn list(&self, reads: &[(u32, Words)]) -> List {
        self.list_at(&reads.iter().map(|&(slot, words)| (self.at(slot), words)).collect::<Vec<_>>())
    }

    fn list_at(&self, reads: &[(u64, Words)]) -> List {
        let rec = |entry: Entry, args: &[u8], slots: Vec<SlotRead>| Rec { seq: self.seq, entry: entry as u16, this: LISTS[0], args: Args::new(args), slots, targets: vec![] };
        let mut calls = vec![rec(Entry::ListReset, &[0; 16], vec![])];
        calls.extend(reads.iter().map(|&(addr, words)| rec(Entry::StencilRef, &[0; 4], vec![SlotRead { addr, words }])));
        calls.push(rec(Entry::ListClose, &[], vec![]));
        Arc::new(calls)
    }

    /// The title wrote `changed` since the last Execute and submits `lists`.
    fn execute(&mut self, changed: &[(u32, Words)], lists: &[&List]) {
        let changed: Vec<_> = changed.iter().map(|&(slot, words)| (self.at(slot), words)).collect();
        self.execute_on(QUEUE, &changed, lists);
    }

    fn execute_on(&mut self, queue: u64, changed: &[(u64, Words)], lists: &[&List]) {
        self.seq += 1;
        let slots: Vec<SlotRead> = changed.iter().map(|&(addr, words)| SlotRead { addr, words }).collect();
        for s in &slots {
            // SAFETY: a slot of the test's own heaps, which nothing else writes.
            unsafe { (s.addr as *mut Words).write_unaligned(s.words) };
        }
        let recs: Vec<_> = lists.iter().map(|l| Some((*l).clone())).collect();
        self.live.call_inner(self.seq, queue, &Call::Execute { lists: LISTS[..lists.len()].to_vec() }, &slots, &recs);
        self.settle();
    }

    /// The helper thread has written its descriptors and the GPU is done: the descriptor buffer is at rest.
    fn settle(&mut self) {
        self.live.be.aside_join();
        self.live.be.wait_gpu();
    }

    /// How many slots `what` writes.
    fn writes(&mut self, what: impl FnOnce(&mut Bench)) -> u64 {
        let before = self.live.be.slot_writes.0;
        what(self);
        self.live.be.slot_writes.0 - before
    }

    /// The words live's cache holds for the slot.
    fn cached(&mut self, slot: u32) -> Words {
        let at = self.at(slot);
        self.live.slot_cache.get(at)
    }

    /// The image the slot shows (0: none).
    fn image(&self, slot: u32) -> u64 {
        self.live.be.shown.0.get(slot as usize).copied().unwrap_or(0)
    }

    /// The slot's bytes in the descriptor buffer, of both arrays, as the GPU reads them.
    fn descriptor(&self, slot: u32) -> Vec<u8> {
        let be = &self.live.be;
        let out = be.d.buffer(256, vk::BufferUsageFlags::TRANSFER_DST, true).expect("buffer");
        let mut to = 0;
        let parts = [0, 1].map(|binding| {
            let size = be.dsz[binding as usize];
            to += size;
            vk::BufferCopy { src_offset: be.desc_off(binding, slot), dst_offset: to - size, size }
        });
        assert!(to <= 256);
        // SAFETY: nothing else runs (`settle` after each Execute), and `one_shot` waits for the copy.
        be.d.one_shot(|cb| unsafe { be.d.dev.cmd_copy_buffer(cb, be.dbuf0.buf, out.buf, &parts) }).expect("copy");
        // SAFETY: a mapped buffer of 256 bytes the GPU is done with.
        unsafe { std::slice::from_raw_parts(out.ptr as *const u8, to as usize) }.to_vec()
    }

    /// What the slot shows, by its descriptor; what the backend holds for it must agree.
    fn shows(&self, slot: u32) -> Shown {
        // (Slot 1002 is never written.)
        let known = [(1002, Shown::Nothing), (self.c_slot, Shown::C), (self.d_slot, Shown::D)];
        let bytes = self.descriptor(slot);
        let by_bytes = known.iter().find(|k| self.descriptor(k.0) == bytes).map_or(Shown::Other, |k| k.1);
        let by_image = known.iter().find(|k| self.image(k.0) == self.image(slot)).map_or(Shown::Other, |k| k.1);
        assert_eq!(by_bytes, by_image, "slot {slot}: its descriptor, and the image the backend has for it");
        by_bytes
    }
}

/// The sun's table at the recorded losses: last use's view in the slot; the title writes null, a list reads the table,
/// the title writes this use's view and submits. The Execute brings that view, the list's record says null.
#[test]
#[ignore = "needs the GPU"]
fn a_null_recorded_before_the_view_was_written_does_not_hide_it() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let list = t.list(&[(5, t.none)]);
    t.execute(&[(5, t.d)], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
    assert_eq!(t.cached(5), t.d);
    assert_eq!(t.live.older_records, OlderRecords { null_over_view: 1, ..Default::default() });
}

/// The same where the Execute's view is of a texture that is made for it (the sun's table has another one at each use).
#[test]
#[ignore = "needs the GPU"]
fn a_null_does_not_hide_a_texture_made_for_the_execute() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let new = t.texture(32, memory(1 << 18));
    let list = t.list(&[(5, t.none)]);
    t.execute(&[(5, new)], &[&list]);
    for _ in 0..2 {
        assert!(![0, t.image(t.c_slot)].contains(&t.image(5)), "the image made");
        assert_eq!(t.shows(5), Shown::Other);
        t.execute(&[], &[]);
    }
}

/// The same with `VKB_EXECUTE_WORDS=0`: the record is written, and counted.
#[test]
#[ignore = "needs the GPU"]
fn switched_off_the_lists_null_is_written() {
    let mut t = Bench::new();
    t.live.execute_words = false;
    let list = t.list(&[(5, t.none)]);
    t.execute(&[(5, t.d)], &[&list]);
    assert_eq!(t.shows(5), Shown::Nothing);
    assert_eq!(std::mem::take(&mut t.live.older_records), OlderRecords { null_over_view: 1, ..Default::default() });
    // The first one's words are the list's: the next is not counted.
    let list = t.list(&[(5, t.none), (5, t.c)]);
    t.execute(&[(5, t.d)], &[&list]);
    assert_eq!(t.shows(5), Shown::C);
    assert_eq!(t.live.older_records, OlderRecords { null_over_view: 1, ..Default::default() });
}

/// Every older record of the Execute, not only the first: the index slot's write is the only one.
#[test]
#[ignore = "needs the GPU"]
fn no_older_record_of_an_execute_writes_the_slot() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let list = t.list(&[(5, t.none), (5, t.c), (5, EMPTY), (5, t.none)]);
    assert_eq!(t.writes(|t| t.execute(&[(5, t.d)], &[&list])), 1);
    assert_eq!(t.shows(5), Shown::D);
    assert_eq!(t.cached(5), t.d);
}

/// A second list of the Execute was recorded after the title wrote the view.
#[test]
#[ignore = "needs the GPU"]
fn an_older_and_a_newer_record_write_nothing() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let (old, new) = (t.list(&[(5, t.none)]), t.list(&[(5, t.d)]));
    assert_eq!(t.writes(|t| t.execute(&[(5, t.d)], &[&old, &new])), 1);
    assert_eq!(t.shows(5), Shown::D);
}

/// The title changes the slot and changes it back: the sync finds nothing to send, a list read the passing words.
#[test]
#[ignore = "needs the GPU"]
fn passing_words_a_list_read_are_not_shown() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    for passing in [t.d, t.none] {
        let list = t.list(&[(5, passing)]);
        t.execute(&[], &[&list]);
        assert_eq!(t.shows(5), Shown::C);
        assert_eq!(t.cached(5), t.c);
    }
}

/// A list is submitted again without being recorded again: it shows the heap as it is at each Execute.
#[test]
#[ignore = "needs the GPU"]
fn a_list_run_again_shows_the_heap_of_its_execute() {
    let mut t = Bench::new();
    let list = t.list(&[(5, t.c)]);
    t.execute(&[(5, t.c)], &[&list]);
    assert_eq!(t.shows(5), Shown::C);
    t.execute(&[(5, t.d)], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
}

/// The view was taken out of the slot after a list read it there: at the Execute the slot is empty.
#[test]
#[ignore = "needs the GPU"]
fn a_view_taken_out_before_the_execute_is_not_shown() {
    for gone in [EMPTY, [0x1234, 5, 6]] {
        let mut t = Bench::new();
        t.execute(&[(5, t.c)], &[]);
        let list = t.list(&[(5, t.c)]);
        t.execute(&[(5, gone)], &[&list]);
        assert_eq!(t.shows(5), Shown::Nothing);
        // The same words again, in an Execute of their own, and the list once more.
        t.execute(&[(5, gone)], &[&list]);
        assert_eq!(t.shows(5), Shown::Nothing);
    }
}

/// A submission held behind a fence runs after a later Execute's index slots were taken in.
#[test]
#[ignore = "needs the GPU"]
fn a_held_list_shows_the_newer_words() {
    let mut t = Bench::new();
    t.live.held.entry(QUEUE).or_default().push_back(Held::Wait { fence: FENCE, value: 1 });
    let list = t.list(&[(5, t.c)]);
    let before = t.live.stats.lists_run;
    t.execute(&[(5, t.c)], &[&list]);
    assert_eq!(t.live.stats.lists_run, before, "the list is held");
    t.execute_on(OTHER_QUEUE, &[(t.at(5), t.d)], &[]);
    t.live.fence_values.insert(FENCE, 1);
    t.live.release(false);
    t.settle();
    assert_eq!(t.live.stats.lists_run, before + 1, "the list ran");
    assert_eq!(t.shows(5), Shown::D);
}

/// A slot no Execute brought: the lists' records are all there is, each newer than the one before.
#[test]
#[ignore = "needs the GPU"]
fn records_of_a_slot_no_execute_brought_are_written() {
    let mut t = Bench::new();
    for (words, shown) in [(t.c, Shown::C), (t.d, Shown::D), (t.none, Shown::Nothing), (t.c, Shown::C)] {
        let list = t.list(&[(5, words)]);
        t.execute(&[], &[&list]);
        assert_eq!(t.shows(5), shown);
    }
}

/// The backend dropped the slot's words (`uncache`): the list's record is written.
#[test]
#[ignore = "needs the GPU"]
fn a_slot_the_backend_dropped_takes_the_lists_words() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let at = t.at(5);
    t.live.be.uncache.push(at);
    let list = t.list(&[(5, t.d)]);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
}

/// A refused slot is null and keeps the Execute's words until there is room (residency/refused.rs): an older record does
/// not fill it meanwhile. Here by the refusal's own two steps; a full card is not made.
#[test]
#[ignore = "needs the GPU"]
fn an_older_record_does_not_fill_a_refused_slot() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    t.live.be.write_null_slot(5);
    let list = t.list(&[(5, t.d)]);
    t.execute(&[], &[&list]);
    assert_eq!((t.shows(5), t.cached(5)), (Shown::Nothing, t.c));
    // Room again, as `drain_refused` has it.
    let at = t.at(5);
    t.live.be.uncache.push(at);
    t.live.be.retry_slots.push(at);
    t.execute(&[], &[&list]);
    assert_eq!(t.image(5), t.image(t.d_slot), "words read at the replay, then the list's");
}

/// Words read again at the replay (`retry_slot_reads`) are not an Execute's: the list's record is written over them.
#[test]
#[ignore = "needs the GPU"]
fn a_slot_written_again_takes_the_lists_words() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let at = t.at(5);
    t.live.be.uncache.push(at);
    t.live.be.retry_slots.push(at);
    t.execute(&[], &[]);
    assert_eq!((t.shows(5), t.cached(5)), (Shown::C, t.c), "written again from title memory");
    let list = t.list(&[(5, t.d)]);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
}

/// The heap sync does not cover the heap: an Execute may lack a write, so a list's record is written as it comes.
#[test]
#[ignore = "needs the GPU"]
fn in_a_heap_without_the_sync_the_lists_words_are_written() {
    let mut t = Bench::new();
    t.live.be.heaps.get_mut(&HEAP_ID).expect("heap").synced = false;
    t.live.be.rebuild_view_heaps();
    let list = t.list(&[(5, t.c)]);
    t.execute(&[(5, t.d)], &[&list]);
    assert_eq!(t.shows(5), Shown::C);
}

/// In another view heap, the same.
#[test]
#[ignore = "needs the GPU"]
fn outside_the_primary_heap_the_lists_words_are_written() {
    let mut t = Bench::new();
    let at = t.second_heap() + 9 * 32;
    let list = t.list_at(&[(at, t.c)]);
    t.execute_on(QUEUE, &[(at, t.d)], &[&list]);
    assert_eq!(t.live.slot_cache.get(at), t.c);
    // (Both heaps' slots are the descriptor buffer's: slot 9.)
    assert_eq!(t.shows(9), Shown::C);
}

/// Between two slots of the primary heap, the same.
#[test]
#[ignore = "needs the GPU"]
fn between_two_slots_the_lists_words_are_written() {
    let mut t = Bench::new();
    let at = t.at(5) + 16;
    let list = t.list_at(&[(at, t.c)]);
    t.execute_on(QUEUE, &[(at, t.d)], &[&list]);
    assert_eq!(t.live.slot_cache.get(at), t.c);
}

/// Two view heaps share the descriptors by index: what the other heap's slot 5 got is what slot 5 shows, whatever an
/// Execute brought for it before. A list's record of it is written, as without the rule.
#[test]
#[ignore = "needs the GPU"]
fn with_two_view_heaps_the_lists_words_are_written() {
    let mut t = Bench::new();
    t.execute(&[(5, t.c)], &[]);
    let second = t.second_heap();
    t.execute_on(QUEUE, &[(second + 5 * 32, t.d)], &[]);
    assert_eq!(t.shows(5), Shown::D);
    let list = t.list(&[(5, t.none)]);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::Nothing);
    // The other one released: what was brought before says nothing, what is brought now counts.
    t.execute(&[(5, t.c)], &[]);
    t.live.be.heaps.remove(&(HEAP_ID + 1));
    t.live.be.rebuild_view_heaps();
    let list = t.list(&[(5, t.d)]);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::D);
    t.execute(&[(5, t.c)], &[&list]);
    assert_eq!(t.shows(5), Shown::C);
}

/// Words the view table has no view for (past it, of an older generation, of a shape it does not have): the slot
/// names nothing, whoever brought them.
#[test]
#[ignore = "needs the GPU"]
fn words_without_a_view_show_nothing() {
    let mut t = Bench::new();
    for gone in [PAST_THE_TABLE, [t.c[0], t.c[1], t.c[2] + 1], NO_SHAPE] {
        t.execute(&[(5, t.c)], &[]);
        t.execute(&[(5, gone)], &[]);
        assert_eq!(t.shows(5), Shown::Nothing, "an Execute's {gone:x?}");
        // A slot no Execute brought.
        let (view, gone_after) = (t.list(&[(6, t.c)]), t.list(&[(6, gone)]));
        t.execute(&[], &[&view]);
        assert_eq!(t.shows(6), Shown::C);
        t.execute(&[], &[&gone_after]);
        assert_eq!(t.shows(6), Shown::Nothing, "a list's {gone:x?}");
    }
}

/// The title empties a slot after such words: it shows nothing, and a list's older record does not fill it. With
/// `VKB_EXECUTE_WORDS=0` the record is written.
#[test]
#[ignore = "needs the GPU"]
fn a_slot_emptied_after_words_without_a_view_shows_nothing() {
    for (on, shown) in [(true, Shown::Nothing), (false, Shown::D)] {
        let mut t = Bench::new();
        t.live.execute_words = on;
        t.execute(&[(5, t.c)], &[]);
        t.execute(&[(5, PAST_THE_TABLE)], &[]);
        let list = t.list(&[(5, t.d)]);
        t.execute(&[(5, EMPTY)], &[]);
        assert_eq!(t.shows(5), Shown::Nothing);
        t.execute(&[], &[&list]);
        assert_eq!(t.shows(5), shown);
    }
}

/// An Execute's words the view table has no view for (past it, or of an older generation) are none to keep: the list's
/// record is written.
#[test]
#[ignore = "needs the GPU"]
fn over_words_without_a_view_the_lists_words_are_written() {
    let mut t = Bench::new();
    for gone in [PAST_THE_TABLE, [t.c[0], t.c[1], t.c[2] + 1]] {
        t.execute(&[(5, t.c)], &[]);
        let list = t.list(&[(5, t.d)]);
        t.execute(&[(5, gone)], &[&list]);
        assert_eq!(t.shows(5), Shown::D);
    }
}

/// A list brought the words first, an Execute the same ones after it: from then on they are the Execute's.
#[test]
#[ignore = "needs the GPU"]
fn words_an_execute_brings_again_are_the_executes() {
    let mut t = Bench::new();
    let (first, old) = (t.list(&[(5, t.c)]), t.list(&[(5, t.d)]));
    t.execute(&[], &[&first]);
    t.execute(&[(5, t.c)], &[]);
    t.execute(&[], &[&old]);
    assert_eq!(t.shows(5), Shown::C);
}

/// Each kind of older record is counted as what it shows: a constant buffer at address 0 is a null, a ray-tracing
/// structure's view names no resource and is none.
#[test]
#[ignore = "needs the GPU"]
fn older_records_are_counted_by_what_they_show() {
    let mut t = Bench::new();
    let null_constants = t.entry(View::Constant { address: 0, size: 0 });
    let structure = t.entry(View::Shader { resource: 0, desc: Some([0, crate::viewdesc::SRV_STRUCTURE, 0x1688, 0, 0x10_0000, 0, 0, 0, 0, 0]) });
    for (execute, record, counted) in [
        (t.c, null_constants, OlderRecords { null_over_view: 1, ..Default::default() }),
        (t.none, t.c, OlderRecords { view_over_null: 1, ..Default::default() }),
        (t.none, structure, OlderRecords { view_over_null: 1, ..Default::default() }),
        (t.c, t.d, OlderRecords { other: 1, ..Default::default() }),
        (t.none, EMPTY, OlderRecords { other: 1, ..Default::default() }),
    ] {
        let list = t.list(&[(5, record)]);
        t.execute(&[(5, execute)], &[&list]);
        assert_eq!(std::mem::take(&mut t.live.older_records), counted, "{record:x?} over {execute:x?}");
    }
}

/// Another heap is made where the old one was: what the old one's Executes brought says nothing about its slots.
#[test]
#[ignore = "needs the GPU"]
fn a_heap_made_in_the_same_place_starts_anew() {
    let mut t = Bench::new();
    t.execute(&[(5, t.d)], &[]);
    t.live.be.heaps.remove(&HEAP_ID);
    t.live.be.rebuild_view_heaps();
    t.live.be.heaps.insert(HEAP_ID + 1, crate::Heap { kind: 0, start: t.heap, count: SLOTS, made: 2, synced: true });
    t.live.be.rebuild_view_heaps();
    let list = t.list(&[(5, t.c)]);
    t.execute(&[], &[&list]);
    assert_eq!(t.shows(5), Shown::C);
}

/// Two textures at one address, A's slot 5 nulled when B's was made (slot 6). A list read slot 5 before that, and the
/// title has written B's view there since: A does not come back over B.
#[test]
#[ignore = "needs the GPU"]
fn an_old_record_does_not_bring_back_a_superseded_texture() {
    let (mut t, a, b) = superseded();
    let old = t.list(&[(5, a)]);
    let shown = t.image(6);
    t.execute(&[(5, b)], &[&old]);
    assert_eq!((t.image(5), t.image(6)), (shown, shown));
}

/// The title still has A in slot 5 and a list uses it: made at that use.
#[test]
#[ignore = "needs the GPU"]
fn a_superseded_slot_is_made_at_its_first_use_by_a_list() {
    let (mut t, a, _) = superseded();
    let list = t.list(&[(5, a)]);
    t.execute(&[], &[&list]);
    t.execute(&[], &[]);
    assert_ne!(t.image(5), 0);
}

/// The title emptied A's slot: a list that read A there before does not bring it back.
#[test]
#[ignore = "needs the GPU"]
fn a_superseded_slot_the_title_emptied_stays_empty() {
    let (mut t, a, _) = superseded();
    let old = t.list(&[(5, a)]);
    let shown = t.image(6);
    t.execute(&[(5, EMPTY)], &[&old]);
    t.execute(&[], &[]);
    assert_eq!((t.image(5), t.image(6)), (0, shown));
}

/// The title emptied A's slot and put A back: null until a list uses it, made at that use.
#[test]
#[ignore = "needs the GPU"]
fn a_superseded_slot_emptied_and_filled_again_is_made_at_its_first_use() {
    let (mut t, a, _) = superseded();
    t.execute(&[(5, EMPTY)], &[]);
    t.execute(&[(5, a)], &[]);
    assert_eq!(t.image(5), 0);
    let list = t.list(&[(5, a)]);
    t.execute(&[], &[&list]);
    t.execute(&[], &[]);
    assert_ne!(t.image(5), 0);
}

/// A's words come again with an Execute and no list uses them: nothing is made, B stays.
#[test]
#[ignore = "needs the GPU"]
fn a_superseded_slot_is_not_made_at_the_index_slots() {
    let (mut t, a, _) = superseded();
    let shown = t.image(6);
    t.execute(&[(5, a)], &[]);
    t.execute(&[], &[]);
    assert_eq!((t.image(5), t.image(6)), (0, shown));
}

fn superseded() -> (Bench, Words, Words) {
    let mut t = Bench::new();
    let address = memory(1 << 18);
    let (a, b) = (t.texture(64, address), t.texture(128, address));
    for (slot, words) in [(5, a), (6, b)] {
        t.execute(&[(slot, words)], &[]);
        t.execute(&[], &[]);
        assert_ne!(t.image(slot), 0, "slot {slot} shows its texture");
    }
    assert_eq!(t.image(5), 0, "A is superseded");
    (t, a, b)
}

/// Any order of writes, records and Executes ends as if each list had read, when it was recorded, what its Execute
/// brought: slot s of the one half against slot s of the other.
#[test]
#[ignore = "needs the GPU"]
fn any_order_ends_as_if_the_lists_had_read_at_the_execute() {
    const N: u32 = 24;
    const HALF: u32 = 100;
    let mut t = Bench::new();
    let all = [t.c, t.d, t.none, EMPTY];
    // xorshift64.
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut below = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (((state >> 32) * n) >> 32) as u32
    };
    // What the Executes brought for each slot.
    let mut brought = [None; N as usize];
    for round in 0..40 {
        let mut changed = vec![];
        for _ in 0..below(8) {
            let (slot, words) = (below(N.into()), all[below(4) as usize]);
            changed.push((slot, words));
            brought[slot as usize] = Some(words);
        }
        let reads: Vec<(u32, Words)> = (0..below(12)).map(|_| (below(N.into()), all[below(4) as usize])).collect();
        let ideal: Vec<(u32, Words)> = reads.iter().map(|&(slot, words)| (slot + HALF, brought[slot as usize].unwrap_or(words))).collect();
        let (left, right) = (t.list(&reads), t.list(&ideal));
        changed.extend(changed.clone().into_iter().map(|(slot, words)| (slot + HALF, words)));
        t.execute(&changed, &[&left, &right]);
        for slot in 0..N {
            assert_eq!(t.image(slot), t.image(slot + HALF), "round {round}, slot {slot}, changed {changed:x?}, read {reads:x?}");
        }
    }
    for slot in 0..N {
        assert_eq!(t.shows(slot), t.shows(slot + HALF), "slot {slot} in the end");
    }
}
