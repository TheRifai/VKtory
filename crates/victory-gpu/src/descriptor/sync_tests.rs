//! The heap sync seen from vkback's side: what the event stream leaves in a slot, held against title memory. The title's
//! own calls and byte copies go in; [`Title`] applies the slot events in order, as vkback does.
//!
//! The rule under test: after an Execute, a slot holds the words last remembered for it, or its page is still marked
//! written or kept as not read yet. So once the title stops writing, one more Execute makes every slot right.

use super::{Heap, VIEW_TAG, copy_simple, create_heap, create_placed_srv};
use crate::object::{S_OK, This, guid};
use crate::record::{CALL, CREATE, Entry, SLOTS};
use crate::vklive::tap::Tap;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::Duration;

/// Where a test may step in between two steps of the code under test: what is set there runs once, on the thread that
/// comes by first.
pub(crate) mod pause {
    use std::sync::Mutex;

    /// A part of a heap was compared with the records last seen; what changed is not sent yet.
    pub(crate) const COMPARED: usize = 0;
    /// All parts of a heap were looked at and something was found, which is not with the waiting slots yet.
    pub(crate) const LOOKED: usize = 1;
    /// An Execute took the waiting slots and has not written them yet.
    pub(crate) const TAKEN: usize = 2;
    /// A call's own sending read a slot's words and has not numbered them yet.
    pub(crate) const CALL_READ: usize = 3;
    /// A slot is being marked to be sent again: its word of marks was read and is not written yet.
    pub(crate) const MARKING: usize = 4;

    type Step = Box<dyn FnOnce() + Send>;
    static AT: [Mutex<Option<Step>>; 5] = [const { Mutex::new(None) }; 5];

    pub(super) fn set(at: usize, step: impl FnOnce() + Send + 'static) {
        *AT[at].lock().unwrap() = Some(Box::new(step));
    }

    pub(super) fn clear() {
        AT.iter().for_each(|a| drop(a.lock().unwrap_or_else(|e| e.into_inner()).take()));
    }

    pub(crate) fn here(at: usize) {
        let step = AT[at].lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(step) = step {
            step();
        }
    }
}

const SLOT: u64 = 32;
const PAGE: usize = crate::watch::PAGE;
/// Three watch pages of views.
const COUNT: u32 = (3 * PAGE / SLOT as usize) as u32;
/// How long a step waits for a thread that the code under test makes wait for that very step.
const PATIENCE: Duration = Duration::from_millis(400);

type Record = [u64; 4];

/// One test at a time: an Execute syncs every heap there is and takes all waiting slots.
static ALONE: Mutex<()> = Mutex::new(());

pub(crate) struct Alone(#[expect(dead_code, reason = "held")] MutexGuard<'static, ()>);

pub(crate) fn alone() -> Alone {
    Alone(ALONE.lock().unwrap_or_else(|e| e.into_inner()))
}

impl Drop for Alone {
    /// A step that was set and never came by (a test that failed) is not the next test's.
    fn drop(&mut self) {
        pause::clear();
    }
}

struct Title {
    _alone: Alone,
    tap: Tap,
    /// Released when this ends.
    heap: *const Heap,
    start: u64,
    /// Views the title made outside the heap.
    views: Vec<Record>,
    /// The words vkback holds, by slot, after the events read so far.
    held: RefCell<Held>,
}

type Held = HashMap<u32, [u32; 3]>;

/// A write as the title's: plain bytes, no call.
fn put(to: u64, record: Record) {
    // SAFETY: a slot of the test's heap, or of its own records.
    unsafe { (to as *mut Record).write_volatile(record) };
}

fn get(from: u64) -> Record {
    // SAFETY: as `put`.
    unsafe { (from as *const Record).read_volatile() }
}

/// A submission of no lists on queue `queue` (a name: nothing looks behind it). It syncs the heaps.
fn execute(queue: usize) {
    crate::queue::execute(queue as This, 0, std::ptr::dangling());
}

/// The same, without a sync of the heaps: it only takes the waiting slots along.
fn execute_without_sync(queue: usize) {
    crate::queue::execute(queue as This, 0, std::ptr::null());
}

/// At step `at`, another thread does `what`, and the step waits for it: until it is done, or, where the code under test
/// makes it wait for this very step, for [`PATIENCE`]. Gives the thread, to be joined.
pub(crate) fn meanwhile(at: usize, what: impl FnOnce() + Send + 'static) -> mpsc::Receiver<std::thread::JoinHandle<()>> {
    let (joined, joining) = mpsc::channel();
    pause::set(at, move || {
        let (tell, told) = mpsc::channel();
        let other = std::thread::spawn(move || {
            let _ = tell.send(());
            what();
            let _ = tell.send(());
        });
        // It runs; from here on it has its time.
        told.recv().unwrap();
        let _ = told.recv_timeout(PATIENCE);
        joined.send(other).unwrap();
    });
    joining
}

/// Waits for the thread of [`meanwhile`]; its step must have come by.
pub(crate) fn join(other: mpsc::Receiver<std::thread::JoinHandle<()>>) {
    other.try_recv().expect("the step came by").join().unwrap();
}

impl Title {
    /// A heap in write-watched memory.
    fn new() -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a fresh allocation. Never freed (the heap in it is released: `drop`).
        Title::placed(|size| unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as u64)
    }

    /// A heap in a view of a section, where a write is known by its fault on a page made read-only (`watch::guard`).
    fn in_a_view() -> Title {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        // SAFETY: a fresh section, mapped whole. Never unmapped.
        Title::placed(|size| unsafe {
            let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size as u32, std::ptr::null());
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size).Value as u64;
            CloseHandle(section);
            view
        })
    }

    /// A placed, shader-visible heap of [`COUNT`] views in the memory `of` so many bytes, synced once.
    fn placed(of: impl FnOnce(usize) -> u64) -> Title {
        let alone = alone();
        let size = COUNT as usize * SLOT as usize;
        let start = of(size);
        assert_ne!(start, 0);
        // The description, then where the title wants it.
        let desc = [0, COUNT, 1, 0, start as u32, (start >> 32) as u32, size as u32, 0];
        let iid = guid(0x8efb_471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);
        let mut out = std::ptr::null();
        let tap = Tap::new();
        assert_eq!(create_heap(std::ptr::null(), desc.as_ptr().cast(), &iid, &mut out), S_OK);
        // SAFETY: just made, released when the title ends.
        let made = unsafe { &*out.cast::<Heap>() };
        assert_eq!(made.start, start);
        assert!(made.written.is_some(), "the heap's memory is watched");
        let views = (0..16u64).map(Title::view).collect();
        let title = Title { _alone: alone, tap, heap: out.cast(), start, views, held: RefCell::default() };
        execute(1);
        title
    }

    /// The record of a view of a buffer at address `n` * 64 KiB.
    fn view(n: u64) -> Record {
        const BUFFER: [u32; 14] = [1, 0, 0, 0, 65536, 0, 1, 1, 1, 0, 1, 0, 1, 0];
        let address = 0x10_0000_0000 + n * 0x1_0000;
        let desc = [0u32, 1, 0x1688, 0, 0, 0, 256, 16, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
        let mut record: Record = [0; 4];
        create_placed_srv(std::ptr::null(), &BUFFER, &desc, std::ptr::from_mut(&mut record) as u64);
        assert_eq!(record[0] as u32, VIEW_TAG);
        record
    }

    fn at(&self, slot: u32) -> u64 {
        self.start + u64::from(slot) * SLOT
    }

    /// Reads the events since the last look, as vkback takes them. What it held at the first Execute among them on
    /// `queue`, if there is one.
    fn look(&self, queue: Option<usize>) -> Option<Held> {
        let (mut held, mut then) = (self.held.borrow_mut(), None);
        for (kind, _, payload) in self.tap.more() {
            if kind == SLOTS {
                for s in payload.chunks_exact(20) {
                    let word = |i: usize| u32::from_le_bytes(s[8 + 4 * i..12 + 4 * i].try_into().unwrap());
                    let at = u64::from_le_bytes(s[..8].try_into().unwrap());
                    if (self.start..self.at(COUNT)).contains(&at) {
                        held.insert(((at - self.start) / SLOT) as u32, [word(0), word(1), word(2)]);
                    }
                }
            } else if kind == CALL && then.is_none() && payload[..2] == (Entry::Execute as u16).to_le_bytes() {
                let on = u64::from_le_bytes(payload[2..10].try_into().unwrap()) as usize;
                then = (queue == Some(on)).then(|| held.clone());
            }
        }
        then
    }

    /// The words vkback holds for `slot` now.
    fn held(&self, slot: u32) -> Option<[u32; 3]> {
        self.look(None);
        self.held.borrow().get(&slot).copied()
    }

    /// The slots where vkback holds other words than title memory. (No view in memory and none there: the same.)
    fn wrong(&self) -> Vec<u32> {
        self.look(None);
        let now = self.held.borrow();
        (0..COUNT)
            .filter(|&slot| {
                let r = get(self.at(slot));
                let memory = [r[0] as u32, (r[0] >> 32) as u32, r[1] as u32];
                let held = now.get(&slot).copied().unwrap_or_default();
                held != memory && (held[0] == VIEW_TAG || memory[0] == VIEW_TAG)
            })
            .collect()
    }
}

impl Drop for Title {
    fn drop(&mut self) {
        // So that the next test's Executes do not sync this one's heap too. (The threads are joined.)
        crate::object::release_boxed::<Heap>(self.heap.cast());
    }
}

fn words(r: Record) -> [u32; 3] {
    [r[0] as u32, (r[0] >> 32) as u32, r[1] as u32]
}

/// The creation of a heap the sync covers names the heap's address: vkback holds an Execute's words for title memory
/// only then (frame `Kind::DescriptorHeap::synced`).
#[test]
fn a_synced_heap_says_so_in_its_creation() {
    let t = Title::new();
    let made = (t.heap as u64).to_le_bytes();
    let events = t.tap.events();
    // Entry, device, the object made, the number of addresses, the addresses.
    let of_it: Vec<_> = events.iter().filter(|(kind, _, p)| *kind == CREATE && p[10..18] == made).collect();
    let [(_, _, p)] = of_it[..] else { panic!("{} creations of the heap", of_it.len()) };
    assert_eq!(p[18..22], 1u32.to_le_bytes());
    assert_eq!(p[22..30], t.start.to_le_bytes());
}

#[test]
fn bytes_the_title_copies_reach_vkback() {
    let t = Title::new();
    put(t.at(5), t.views[0]);
    put(t.at(COUNT - 1), t.views[1]);
    execute(1);
    assert_eq!(t.held(5), Some(words(t.views[0])));
    assert_eq!(t.wrong(), []);
    put(t.at(5), [0; 4]);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// The sync last saw V; a call writes N, which goes out by itself; the title copies V back.
#[test]
fn a_record_put_back_after_a_call_changed_it_is_sent() {
    let t = Title::new();
    let (v, n) = (t.views[0], t.views[1]);
    put(t.at(5), v);
    execute(1);
    copy_simple(std::ptr::null(), 1, t.at(5), std::ptr::from_ref(&n) as u64, 0);
    put(t.at(5), v);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// The title copies a record onto itself: nothing is written (`VICTORY_SAME_RECORDS`), so no look comes by the slot, and what
/// went out is what was remembered. Where the same record got there as bytes the sync has not seen, the call sends words
/// the sync does not know, and the record put back afterwards must go out all the same.
fn copied_onto_itself(t: &Title) {
    let (v, n) = (t.views[0], t.views[1]);
    // The second on another watch page: the first one's is not written again.
    let (still, other) = (5, 5 + PAGE as u32 / SLOT as u32);
    let onto_itself = |slot: u32| copy_simple(std::ptr::null(), 1, t.at(slot), std::ptr::from_ref(&get(t.at(slot))) as u64, 0);
    for slot in [still, other] {
        put(t.at(slot), v);
    }
    execute(1);
    onto_itself(still);
    put(t.at(other), n);
    onto_itself(other);
    assert_eq!(t.held(other), Some(words(v)), "not sent before an Execute");
    execute_without_sync(1);
    assert_eq!((t.held(still), t.held(other)), (Some(words(v)), Some(words(n))), "the calls' own sending");
    put(t.at(other), v);
    let before = t.held.take();
    execute(1);
    t.look(None);
    assert_eq!(t.held.borrow().keys().copied().collect::<Vec<_>>(), [other], "a look came by the other only");
    let since = t.held.replace(before);
    t.held.borrow_mut().extend(since);
    assert_eq!(t.wrong(), []);
}

#[test]
fn a_record_copied_onto_itself_leaves_every_slot_right() {
    copied_onto_itself(&Title::new());
}

/// The same in view memory, and the record a call changes and the title puts back.
#[test]
fn in_a_view_every_slot_is_right_after_a_call_too() {
    let t = Title::in_a_view();
    execute(1);
    assert!((0..3).all(|page| crate::watch::guarded(t.start as usize + page * PAGE, t.start as usize + (page + 1) * PAGE)), "told by their faults");
    copied_onto_itself(&t);
    let (v, n) = (t.views[2], t.views[3]);
    let slot = COUNT - 1;
    put(t.at(slot), v);
    execute(1);
    copy_simple(std::ptr::null(), 1, t.at(slot), std::ptr::from_ref(&n) as u64, 0);
    put(t.at(slot), v);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// The same where the page cannot be read in the round after the call: its mark is kept with it.
#[test]
fn a_record_put_back_on_a_page_not_there_is_sent_later() {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READWRITE, VirtualProtect};
    let t = Title::new();
    let (v, n) = (t.views[0], t.views[1]);
    let protect = |to: u32| {
        let mut old = 0;
        // SAFETY: the first page of the test's heap.
        assert_ne!(unsafe { VirtualProtect(t.start as *const _, 4096, to, &mut old) }, 0);
    };
    put(t.at(5), v);
    execute(1);
    copy_simple(std::ptr::null(), 1, t.at(5), std::ptr::from_ref(&n) as u64, 0);
    put(t.at(5), v);
    protect(PAGE_NOACCESS);
    execute(1);
    assert_eq!(t.held(5), Some(words(n)), "the call's own sending");
    protect(PAGE_READWRITE);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// The sync remembers V; the title writes N before the record goes out, and V again after.
#[test]
fn what_goes_out_is_what_is_remembered() {
    let t = Title::new();
    let (v, n, at) = (t.views[0], t.views[1], t.at(5));
    put(at, v);
    pause::set(pause::COMPARED, move || put(at, n));
    execute(1);
    put(at, v);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// The question what was written gets no answer: that is not "nothing".
#[test]
fn a_failed_watch_query_is_not_nothing_written() {
    let t = Title::new();
    put(t.at(5), t.views[0]);
    let before = super::sync::NO_ANSWER.load(SeqCst);
    crate::watch::FAIL_A_TAKE.store(t.start as usize, SeqCst);
    execute(1);
    assert_eq!(crate::watch::FAIL_A_TAKE.load(SeqCst), 0, "this heap was asked about");
    assert_eq!(super::sync::NO_ANSWER.load(SeqCst), before + 1);
    assert_eq!(t.wrong(), []);
}

/// What the sync found lands after a newer write, sent by its call, went out with another Execute. The next one repairs it.
#[test]
fn an_older_find_that_lands_last_is_repaired() {
    an_older_find_lands_last(|views| views[1]);
}

/// The same where the newer write leaves no view in the slot.
#[test]
fn an_older_find_that_lands_last_in_an_emptied_slot_is_repaired() {
    an_older_find_lands_last(|_| [0; 4]);
}

/// What a call that wrote slot `index`, at `at`, of the heap at `heap` does next. (Without the list of heaps, which the
/// thread a step runs on may hold.)
fn call_sends(heap: usize, index: u32, at: u64) {
    // SAFETY: the test's heap, released only after its threads are joined.
    unsafe { &*(heap as *const Heap) }.sent.as_ref().unwrap().send(index, at);
}

/// One thread reads slot 5 (V) at step `at`; another writes N there and sends it before the first numbers what it read.
/// N is the later read, so N must win, without any sync to repair it. `first`: the read that comes to that step;
/// `second`: the one that meets it.
fn the_later_read_wins(step: usize, first: fn(usize, u64), second: fn(usize, u64)) {
    let t = Title::new();
    let (v, n, at, heap) = (t.views[0], t.views[1], t.at(5), t.heap as usize);
    put(at, v);
    let other = meanwhile(step, move || {
        put(at, n);
        second(heap, at);
    });
    first(heap, at);
    join(other);
    execute_without_sync(1);
    assert_eq!(t.held(5), Some(words(n)));
}

#[test]
fn a_call_that_reads_after_a_look_has_the_higher_number() {
    the_later_read_wins(pause::COMPARED, |_, _| execute(1), |heap, at| call_sends(heap, 5, at));
}

#[test]
fn a_look_that_reads_after_a_call_has_the_higher_number() {
    the_later_read_wins(pause::CALL_READ, |heap, at| call_sends(heap, 5, at), |_, _| execute(2));
}

fn an_older_find_lands_last(newer: fn(&[Record]) -> Record) {
    let t = Title::new();
    let (v, n, at, heap) = (t.views[0], newer(&t.views), t.at(5), t.heap as usize);
    put(at, v);
    pause::set(pause::LOOKED, move || {
        // As a call does it (`record`), without the list of heaps, which this thread holds.
        put(at, n);
        call_sends(heap, 5, at);
        execute_without_sync(2);
    });
    execute(1);
    assert_eq!(t.held(5), Some(words(v)), "the order this test is about");
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// Two queues at once: one takes the waiting slots, the other takes newer ones and is first to write them.
#[test]
fn slots_go_out_in_the_order_they_were_taken() {
    let t = Title::new();
    let (v, n, at) = (t.views[0], t.views[1], t.at(5));
    put(at, v);
    let other = meanwhile(pause::TAKEN, move || {
        put(at, n);
        execute(2);
    });
    execute(1);
    join(other);
    execute(1);
    assert_eq!(get(at), n);
    assert_eq!(t.wrong(), []);
}

/// A page that cannot be read in the round that took it is looked at again.
#[test]
fn a_page_not_there_for_one_round_is_not_lost() {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READWRITE, VirtualProtect};
    let t = Title::new();
    // The last 4 KiB of the second watch page.
    let at = t.start + 2 * PAGE as u64 - 4096;
    let slot = ((at - t.start) / SLOT) as u32;
    put(t.at(slot - 1), t.views[0]);
    put(at, t.views[1]);
    put(t.at(slot + 130), t.views[2]);
    let protect = |to: u32| {
        let mut old = 0;
        // SAFETY: a page of the test's heap.
        assert_ne!(unsafe { VirtualProtect(at as *const _, 4096, to, &mut old) }, 0);
    };
    protect(PAGE_NOACCESS);
    execute(1);
    protect(PAGE_READWRITE);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// While a page cannot be read, what is written on the other pages of its watch page goes out all the same, round after
/// round; what was written on the page itself goes out once it can be read.
#[test]
fn a_page_not_there_hides_no_other_page() {
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READWRITE, VirtualProtect};
    let t = Title::new();
    // The second watch page, and a slot on each of its pages. The first of these goes.
    let base = t.start + PAGE as u64;
    let slots: Vec<u32> = (0..PAGE as u64 / 4096).map(|page| ((base + page * 4096 - t.start) / SLOT) as u32 + 7).collect();
    let protect = |to: u32| {
        let mut old = 0;
        // SAFETY: a page of the test's heap.
        assert_ne!(unsafe { VirtualProtect(base as *const _, 4096, to, &mut old) }, 0);
    };
    put(t.at(slots[0]), t.views[9]);
    for round in 0..3 {
        slots[1..].iter().for_each(|&slot| put(t.at(slot), t.views[round]));
        protect(PAGE_NOACCESS);
        execute(1);
        let hidden: Vec<u32> = slots[1..].iter().copied().filter(|&slot| t.held(slot) != Some(words(t.views[round]))).collect();
        assert_eq!(hidden, [], "round {round}");
    }
    protect(PAGE_READWRITE);
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// A second Execute, while the first has taken the heap's writes and not yet passed them on, does not go out without them.
#[test]
fn a_second_execute_waits_for_what_the_first_found() {
    let t = Title::new();
    put(t.at(5), t.views[0]);
    let other = meanwhile(pause::LOOKED, || execute(2));
    execute(1);
    join(other);
    let then = t.look(Some(2)).expect("the second Execute went out");
    assert_eq!(then.get(&5), Some(&words(t.views[0])));
}

/// Title threads that write bytes and make calls, beside two that submit. When all stop, one more Execute and every slot
/// is right.
#[test]
fn when_the_title_stops_one_more_execute_makes_every_slot_right() {
    use std::sync::atomic::AtomicBool;
    let t = Title::new();
    // Few slots and few views, so that a slot often gets back what it held.
    let slots: Vec<u64> = (0..48).map(|i| t.at(i * 61)).collect();
    for round in 0..40u64 {
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let (stop, slots, views) = (&stop, &slots, &t.views);
            for thread in 0..3u64 {
                s.spawn(move || {
                    let mut seed = (round * 3 + thread) | 1 << 40;
                    let mut random = move |n: usize| {
                        seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                        (seed >> 33) as usize % n
                    };
                    while !stop.load(SeqCst) {
                        let (at, view) = (slots[random(slots.len())], random(4));
                        let record = if view == 3 { [0; 4] } else { views[view] };
                        if thread == 2 {
                            copy_simple(std::ptr::null(), 1, at, std::ptr::from_ref(&record) as u64, 0);
                        } else {
                            put(at, record);
                        }
                        (0..random(200)).for_each(|_| std::hint::spin_loop());
                    }
                });
            }
            for queue in [2, 3] {
                s.spawn(move || {
                    while !stop.load(SeqCst) {
                        execute(queue);
                    }
                });
            }
            std::thread::sleep(Duration::from_millis(20));
            stop.store(true, SeqCst);
        });
        execute(1);
        assert_eq!(t.wrong(), [], "round {round}");
    }
}
