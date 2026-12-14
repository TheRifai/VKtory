//! The heap sync seen from vkback's side: what the event stream leaves in a slot, held against title memory. The title's
//! own calls and byte copies go in; [`Model`] applies the slot events in order, as vkback does.
//!
//! The rule under test: after an Execute, a slot holds the words last remembered for it, or its page is still marked
//! written or kept as not read yet, or it is marked to be sent again. So once the title stops writing, one more Execute makes every slot right.

use super::{Heap, VIEW_TAG, copy_simple, create_heap, create_placed_srv};
use crate::object::{S_OK, This, guid};
use crate::record::{CALL, Entry, SLOTS};
use crate::vklive::tap::Tap;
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

    type Step = Box<dyn FnOnce() + Send>;
    static AT: [Mutex<Option<Step>>; 3] = [const { Mutex::new(None) }; 3];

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
/// How long a step waits for a thread that the fixed code makes wait for that very step.
const PATIENCE: Duration = Duration::from_millis(400);

type Record = [u64; 4];

/// One test at a time: an Execute syncs every heap there is and takes all waiting slots.
static ALONE: Mutex<()> = Mutex::new(());

pub(crate) fn alone() -> MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

struct Title {
    _alone: MutexGuard<'static, ()>,
    tap: Tap,
    heap: &'static Heap,
    start: u64,
    /// Views the title made outside the heap.
    views: Vec<Record>,
}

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

impl Title {
    /// A placed, shader-visible heap of [`COUNT`] views in write-watched memory, synced once.
    fn new() -> Title {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let alone = alone();
        pause::clear();
        let size = COUNT as usize * SLOT as usize;
        // SAFETY: a fresh allocation. Never freed: the heap in it stays registered.
        let start = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as u64;
        assert_ne!(start, 0);
        // The description, then where the title wants it.
        let desc = [0, COUNT, 1, 0, start as u32, (start >> 32) as u32, size as u32, 0];
        let iid = guid(0x8efb_471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);
        let mut out = std::ptr::null();
        assert_eq!(create_heap(std::ptr::null(), desc.as_ptr().cast(), &iid, &mut out), S_OK);
        // SAFETY: just made, never released.
        let heap = unsafe { &*out.cast::<Heap>() };
        assert_eq!(heap.start, start);
        assert!(heap.written.is_some(), "the heap's memory is watched");
        let views = (0..16u64).map(Title::view).collect();
        let title = Title { _alone: alone, tap: Tap::new(), heap, start, views };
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

    /// The events so far as vkback takes them: the slots' words, and what they were at each Execute (its queue).
    fn model(&self) -> Model {
        let (mut now, mut executes) = (HashMap::new(), vec![]);
        for (kind, _, payload) in self.tap.events() {
            if kind == SLOTS {
                for s in payload.chunks_exact(20) {
                    let word = |i: usize| u32::from_le_bytes(s[8 + 4 * i..12 + 4 * i].try_into().unwrap());
                    let at = u64::from_le_bytes(s[..8].try_into().unwrap());
                    if (self.start..self.at(COUNT)).contains(&at) {
                        now.insert(((at - self.start) / SLOT) as u32, [word(0), word(1), word(2)]);
                    }
                }
            } else if kind == CALL && payload[..2] == (Entry::Execute as u16).to_le_bytes() {
                executes.push((u64::from_le_bytes(payload[2..10].try_into().unwrap()) as usize, now.clone()));
            }
        }
        Model { now, executes }
    }

    /// The slots where vkback holds other words than title memory. (No view in memory and none there: the same.)
    fn wrong(&self) -> Vec<u32> {
        let model = self.model();
        (0..COUNT)
            .filter(|&slot| {
                let r = get(self.at(slot));
                let memory = [r[0] as u32, (r[0] >> 32) as u32, r[1] as u32];
                let held = model.now.get(&slot).copied().unwrap_or_default();
                held != memory && (held[0] == VIEW_TAG || memory[0] == VIEW_TAG)
            })
            .collect()
    }
}

impl Drop for Title {
    fn drop(&mut self) {
        pause::clear();
    }
}

struct Model {
    now: HashMap<u32, [u32; 3]>,
    executes: Vec<(usize, HashMap<u32, [u32; 3]>)>,
}

fn words(r: Record) -> [u32; 3] {
    [r[0] as u32, (r[0] >> 32) as u32, r[1] as u32]
}

#[test]
fn bytes_the_title_copies_reach_vkback() {
    let t = Title::new();
    put(t.at(5), t.views[0]);
    put(t.at(COUNT - 1), t.views[1]);
    execute(1);
    assert_eq!(t.model().now.get(&5), Some(&words(t.views[0])));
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

fn an_older_find_lands_last(newer: fn(&[Record]) -> Record) {
    let t = Title::new();
    let (v, n, at, heap) = (t.views[0], newer(&t.views), t.at(5), std::ptr::from_ref(t.heap) as usize);
    put(at, v);
    pause::set(pause::LOOKED, move || {
        // As a call does it (`record`), without the list of heaps, which this thread holds.
        put(at, n);
        // SAFETY: the test's heap, which is never released.
        unsafe { &*(heap as *const Heap) }.sent.as_ref().unwrap().send(5, at);
        execute_without_sync(2);
    });
    execute(1);
    assert_eq!(t.model().now.get(&5), Some(&words(v)), "the order this test is about");
    execute(1);
    assert_eq!(t.wrong(), []);
}

/// Two queues at once: one takes the waiting slots, the other takes newer ones and is first to write them.
#[test]
fn slots_go_out_in_the_order_they_were_taken() {
    let t = Title::new();
    let (v, n, at) = (t.views[0], t.views[1], t.at(5));
    put(at, v);
    let (done, wait) = mpsc::channel();
    pause::set(pause::TAKEN, move || {
        std::thread::spawn(move || {
            put(at, n);
            execute(2);
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(PATIENCE);
    });
    execute(1);
    // The other queue may have been made to wait for this one: let it finish.
    for _ in 0..100 {
        if t.model().executes.iter().any(|e| e.0 == 2) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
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

/// A second Execute, while the first has taken the heap's writes and not yet passed them on, does not go out without them.
#[test]
fn a_second_execute_waits_for_what_the_first_found() {
    let t = Title::new();
    put(t.at(5), t.views[0]);
    let (done, wait) = mpsc::channel();
    let (joined, joining) = mpsc::channel();
    pause::set(pause::LOOKED, move || {
        let other = std::thread::spawn(move || {
            execute(2);
            let _ = done.send(());
        });
        let _ = wait.recv_timeout(PATIENCE);
        joined.send(other).unwrap();
    });
    execute(1);
    joining.recv().unwrap().join().unwrap();
    let model = t.model();
    let second = &model.executes.iter().find(|e| e.0 == 2).unwrap().1;
    assert_eq!(second.get(&5), Some(&words(t.views[0])));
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
