//! What of a shader-visible heap went to vkback.
//!
//! Two ways a slot the title wrote gets here: `descriptor::mirror` (descriptor.rs) after a call that
//! writes it (`Create*View`, `CopyDescriptors*`), and `sync_heaps` (sync.rs) for bytes the title
//! copied into a placed heap. A slot goes out when its words hold a view, and once more when the
//! view it last went out with is gone (so vkback nulls it). Kept for that: the words of each slot
//! as `sync_heaps` last saw them (`copied::Copied`), and which slots last went out holding a view.
//! A heap has it from its creation on (`create_heap`). Why it is needed (a slot only a heap index
//! names is read by no list call): docs/learnings/heap-sync.md.
//!
//! **What holds after every Execute, for each slot of a watched heap:** the words vkback has are
//! the ones last seen (`copied`), or the slot's page is still marked written or kept as not read
//! yet. So a slot the title stops writing is right after one more Execute (once its page can be
//! read). What keeps it:
//! - The sync sends the bytes it remembers, read once ([`SentSlots::look`]). Read again for the
//!   sending, they could be others than the ones remembered, and never be corrected.
//! - A call's own sending ([`SentSlots::send`]) is not among the records last seen, so it marks
//!   its slot, and the next look at its page, on the sync's threads, sends that slot again whether
//!   it looks changed or not. (Storing the words instead would not do: what a sync found may go out
//!   after a call's newer words.) A mark on a page no look comes by can
//!   wait: nothing was written there since the last look, so what the call read and sent are the
//!   words that look saw (a record copied onto itself, which writes nothing, is the usual case).
//! - A slot's number is taken with its words read, under its lock: the later read has the higher
//!   number, whichever way it went.
//! - One sync of a heap at a time, from asking what was written to handing on what it found
//!   ([`SentSlots::copied_begin`]): a second submission waits for what the first one took.
//! - A page that cannot be read holds up no other: it alone (4 KiB) is kept, and tried again every
//!   round for as long as it is not there. Not dropped when the title takes it away for good: given
//!   back, it holds zeros without a write that would mark it.
//!
//! Not covered: a page taken away and given back between two syncs, with nothing written on it after it came back; a
//! slot a call sent before the page went too, if the watch forgets that write with the page (not known) (issue #123).
use super::copied::{Copied, Room, Seen};
use crate::record::Loose;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

/// Since the last frame line: slots sent holding a view; slots sent once more because the view
/// they held went (vkback nulls them); slots past the heap's end, not sent; of those sent, the
/// ones sent by a call of the title's, and the ones sent again by the sync after such a call.
static SENT: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const VIEWS: usize = 0;
const NULLED: usize = 1;
const PAST_END: usize = 2;
const BY_CALL: usize = 3;
const AGAIN: usize = 4;

/// Slots per lock stripe: 1,024 slots (16 `u64` words in `sent`, 8 pages of 32-byte views).
/// Contiguous blocks avoid lockstep collisions across worker chunks and let `sync_heaps`
/// acquire one lock per contiguous block instead of one per slot; being a multiple of 64
/// means each `sent` word belongs exclusively to one stripe.
const STRIPE_SHIFT: u32 = 10;
const STRIPES: usize = 256;
/// What the title takes away at once: a page that is not there says nothing of the next.
const KERNEL_PAGE: usize = 4096;
/// `u64` words of a bit per slot in a block of slots.
const BLOCK_WORDS: usize = (1 << STRIPE_SHIFT) / 64;
/// A bit per slot of one block.
type Marks = [u64; BLOCK_WORDS];

#[repr(align(64))]
struct Stripe(Mutex<()>);

#[inline]
fn stripe(index: u32) -> usize {
    (index as usize >> STRIPE_SHIFT) % STRIPES
}

pub(crate) struct SentSlots {
    count: u32,
    /// The records as `sync_heaps` last saw them ([`super::copied::Copied`]).
    copied: Mutex<Seen>,
    /// A bit per slot: the words last sent for it held a view. Each `u64` word belongs to one
    /// block stripe (`1 << STRIPE_SHIFT` is a multiple of 64), so its bits are only read and
    /// written under that stripe's lock.
    sent: Vec<AtomicU64>,
    /// A bit per slot: a call sent words for it, so the next look at its page sends it again. Read
    /// and written as `sent` is.
    again: Vec<AtomicU64>,
    /// Held while a slot's words are read and its loose-read sequence number is reserved: the
    /// title's thread (`mirror`) and `sync_heaps` may inspect one slot at once, and the words read
    /// last must get the highest sequence number. Taken with `copied` held, never before it; a
    /// call takes this one alone.
    locks: Box<[Stripe]>,
    /// Whether `sync_heaps` has read the whole heap once ([`SentSlots::first_look`]).
    looked: AtomicBool,
}

impl SentSlots {
    pub(crate) fn new(count: u32) -> Self {
        SentSlots {
            count,
            copied: Mutex::default(),
            sent: (0..count.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            again: (0..count.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            locks: (0..STRIPES).map(|_| Stripe(Mutex::new(()))).collect(),
            looked: AtomicBool::new(false),
        }
    }

    /// The heap's slots.
    pub(crate) fn count(&self) -> u32 {
        self.count
    }

    /// The records last seen, held ([`super::sync_heaps`]): from before it asks what was written
    /// until what it found is with the waiting slots. With them the ranges left to look at again.
    pub(crate) fn copied_begin(&self, step: usize) -> (Copied<'_>, Vec<(usize, usize)>) {
        Copied::of(&self.copied, self.count, step)
    }

    /// The lock of slot `index`'s block.
    fn hold(&self, index: u32) -> MutexGuard<'_, ()> {
        self.locks[stripe(index)].0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// True once: the first `sync_heaps` of a placed heap reads all of it, not only what the
    /// write watch says was written since the heap was made. The title may have put records
    /// into that memory before it made the heap there, and the console's GPU reads what is in
    /// memory. One pass over the heap: 14 ms for 1.2M slots (vkback's own whole-heap read, vk47).
    pub(crate) fn first_look(&self) -> bool {
        !self.looked.swap(true, Relaxed)
    }

    /// Slot `index`, at `handle`, which a call of the title's wrote, to vkback: its words when
    /// they hold a view; once more when the last words sent held one and these do not. Empty slots
    /// never sent stay out.
    pub(crate) fn send(&self, index: u32, handle: u64) {
        if index >= self.count {
            Self::note_past_end(index, self.count, 1);
            return;
        }
        let _held = self.hold(index);
        // SAFETY: the handle is a descriptor slot in title memory, at least 16 bytes.
        let words = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        #[cfg(test)]
        super::sync_tests::pause::here(super::sync_tests::pause::CALL_READ);
        if let Some(nulled) = self.note(index, words[0] == super::VIEW_TAG) {
            SENT[if nulled { NULLED } else { VIEWS }].fetch_add(1, Relaxed);
            SENT[BY_CALL].fetch_add(1, Relaxed);
            crate::record::slot(handle, words);
            self.mark(index);
        }
    }

    /// Slot `index` is sent again by the next look at its page. Callers hold its block's lock.
    fn mark(&self, index: u32) {
        let word = index as usize / 64;
        let marked = self.again[word].load(Relaxed);
        #[cfg(test)]
        super::sync_tests::pause::here(super::sync_tests::pause::MARKING);
        self.again[word].store(marked | 1 << (index % 64), Relaxed);
    }

    /// The marks of slots `from` to `to`, which lie in one block, taken off and put into `marks`. Callers hold its lock.
    fn take_marks(&self, from: u32, to: u32, marks: &mut Marks) {
        for word in from / 64..to.div_ceil(64) {
            let cur = self.again[word as usize].load(Relaxed);
            if cur == 0 {
                continue;
            }
            // (The range's slots of this word.)
            let low = u64::MAX << (from.max(word * 64) - word * 64);
            let high = u64::MAX >> ((word + 1) * 64 - to.min((word + 1) * 64));
            let taken = cur & low & high;
            self.again[word as usize].store(cur & !taken, Relaxed);
            marks[word as usize % BLOCK_WORDS] |= taken;
        }
    }

    /// Reads the records of `count` slots from `first` on, remembers those that changed and puts
    /// their words, numbered, into `out`, and those of the marked ones, changed or not: a block of
    /// slots at a time, each with its lock held from the read to the number. `start`: the heap's.
    /// The pages that could not be read go into `out.unread`, and the marks on them stay.
    ///
    /// # Safety
    /// No other call beside this one has any of these slots (the holder of `copied` gives them out).
    pub(crate) unsafe fn look(&self, copied: &Copied, first: u32, count: u32, start: u64, step: u64, out: &mut Looked) {
        let end = first.saturating_add(count);
        if end > self.count {
            Self::note_past_end(self.count.max(first), self.count, u64::from(end - self.count.max(first)));
        }
        let (mut at, end) = (first, end.min(self.count));
        while at < end {
            let next = (((at >> STRIPE_SHIFT) + 1) << STRIPE_SHIFT).min(end);
            let title = (start + u64::from(at) * step) as usize;
            out.changed.clear();
            let held = self.hold(at);
            let began = std::time::Instant::now();
            // SAFETY: the caller's.
            let whole = unsafe { copied.read(at, title, (next - at) as usize, &mut out.room, &mut out.changed) };
            let mut marks = [0; BLOCK_WORDS];
            if whole {
                self.take_marks(at, next, &mut marks);
            } else {
                // SAFETY: the caller's.
                unsafe { self.read_by_page(copied, at, next, start, step, &mut marks, out) };
            }
            let read = std::time::Instant::now();
            #[cfg(test)]
            super::sync_tests::pause::here(super::sync_tests::pause::COMPARED);
            out.found += out.changed.len() as u64;
            // SAFETY: the caller's.
            unsafe { self.emit(copied, at, start, step, marks, out) };
            drop(held);
            let copying = std::mem::take(&mut out.room.copying);
            out.ns[0] += copying;
            out.ns[1] += ((read - began).as_nanos() as u64).saturating_sub(copying);
            out.ns[2] += read.elapsed().as_nanos() as u64;
            at = next;
        }
    }

    /// Slots `at` to `end`, of which some could not be read, a page at a time: the others are read
    /// (those done already are as last seen) and their marks go into `marks`; the ones not there go
    /// into `out.unread`. Callers hold the block's lock.
    ///
    /// # Safety
    /// As [`SentSlots::look`], for these slots.
    #[allow(clippy::too_many_arguments)] // `look`'s own, and its marks
    unsafe fn read_by_page(&self, copied: &Copied, mut at: u32, end: u32, start: u64, step: u64, marks: &mut Marks, out: &mut Looked) {
        let all = end - at;
        while at < end {
            let title = (start + u64::from(at) * step) as usize;
            let on_page = (KERNEL_PAGE - title % KERNEL_PAGE) / step as usize;
            let count = (on_page.max(1) as u32).min(end - at);
            // (All of it on one page: that is what was just tried.)
            // SAFETY: the caller's.
            if count == all || !unsafe { copied.read(at, title, count as usize, &mut out.room, &mut out.changed) } {
                out.unread.push((title, title + count as usize * step as usize));
            } else {
                self.take_marks(at, at + count, marks);
            }
            at += count;
        }
    }

    /// Slots of the block `of` is in, as last seen, numbered into `out.loose`: of `out.changed` those
    /// to be sent, and all that `marks` names, each once. Callers hold the block's lock.
    ///
    /// # Safety
    /// As [`SentSlots::look`], for these slots.
    unsafe fn emit(&self, copied: &Copied, of: u32, start: u64, step: u64, mut marks: Marks, out: &mut Looked) {
        let before = out.loose.len();
        let loose = &mut out.loose;
        let mut nulled = 0;
        let mut put = |index: u32, marked: bool| {
            // SAFETY: the caller's slots.
            let words = unsafe { copied.words(index) };
            let view = words[0] == super::VIEW_TAG;
            if let Some(is_null) = self.note(index, view).or(marked.then_some(!view)) {
                nulled += u64::from(is_null);
                loose.push((start + u64::from(index) * step, 0, words));
            }
        };
        let mut again = 0;
        if marks == [0; BLOCK_WORDS] {
            // (Nearly always.)
            out.changed.iter().for_each(|&index| put(index, false));
        } else {
            for &index in &out.changed {
                let (marks, bit) = (&mut marks[index as usize / 64 % BLOCK_WORDS], 1 << (index % 64));
                let marked = *marks & bit != 0;
                *marks &= !bit;
                again += u64::from(marked);
                put(index, marked);
            }
            let block = of >> STRIPE_SHIFT << STRIPE_SHIFT;
            for (word, mut bits) in marks.into_iter().enumerate() {
                while bits != 0 {
                    put(block + word as u32 * 64 + bits.trailing_zeros(), true);
                    bits &= bits - 1;
                    again += 1;
                }
            }
        }
        let added = (out.loose.len() - before) as u64;
        if added == 0 {
            return;
        }
        let base = crate::record::reserve_loose_seq(added);
        for (entry, n) in out.loose[before..].iter_mut().zip(base..) {
            entry.1 = n;
        }
        SENT[VIEWS].fetch_add(added - nulled, Relaxed);
        SENT[NULLED].fetch_add(nulled, Relaxed);
        if again != 0 {
            SENT[AGAIN].fetch_add(again, Relaxed);
        }
    }

    fn note_past_end(index: u32, count: u32, n: u64) {
        if SENT[PAST_END].fetch_add(n, Relaxed) == 0 {
            tracing::warn!(index, count, "standalone: a slot past its heap's end is not sent to vkback (counted)");
        }
    }

    /// Notes what slot `index` holds now (a view or not): whether to send it, and if so whether
    /// it is sent to null a view sent before. Callers hold the slot's stripe lock, which gives
    /// exclusive access to its `sent` word.
    fn note(&self, index: u32, view: bool) -> Option<bool> {
        let bit = 1u64 << (index % 64);
        let word = &self.sent[index as usize / 64];
        let cur = word.load(Relaxed);
        let was = cur & bit != 0;
        if view != was {
            word.store(cur ^ bit, Relaxed);
        }
        (view || was).then_some(!view)
    }
}

/// What one thread's looks at a heap's records found.
#[derive(Default)]
pub(crate) struct Looked {
    /// For vkback, numbered.
    pub(crate) loose: Vec<Loose>,
    /// Slots whose record was not the one last seen.
    pub(crate) found: u64,
    /// What of the ranges looked at could not be read.
    pub(crate) unread: Vec<(usize, usize)>,
    /// Nanoseconds copying records out, comparing them (in place: reading too), and sorting out.
    pub(crate) ns: [u64; 3],
    changed: Vec<u32>,
    room: Room,
}

/// With the frame line: what went to vkback per frame over `frames`.
pub(crate) fn line(frames: f64) {
    let [views, nulled, past, by_call, again] = [VIEWS, NULLED, PAST_END, BY_CALL, AGAIN].map(|i| SENT[i].swap(0, Relaxed));
    if views + nulled + past == 0 {
        return;
    }
    tracing::info!(
        "standalone: heap slots sent to vkback per frame: {:.0} holding a view, {:.1} nulled (their view went); {} past a heap's end not sent; \
         {:.1} of them by a call, {:.1} sent again by the sync after one",
        views as f64 / frames,
        nulled as f64 / frames,
        past,
        by_call as f64 / frames,
        again as f64 / frames
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_are_sent_and_a_slot_that_lost_its_view_once_more() {
        let s = SentSlots::new(130);
        // Never sent and empty: stays out.
        assert_eq!(s.note(129, false), None);
        // A view: sent, every time it is written.
        assert_eq!(s.note(129, true), Some(false));
        assert_eq!(s.note(129, true), Some(false));
        // Its view went: sent once to null it, then left out.
        assert_eq!(s.note(129, false), Some(true));
        assert_eq!(s.note(129, false), None);
        // Neighbours in the same word are their own.
        assert_eq!(s.note(128, false), None);
    }

    #[test]
    fn the_first_look_is_whole_once() {
        let s = SentSlots::new(4);
        assert!(s.first_look());
        assert!(!s.first_look());
    }

    /// All of `mem` looked at, as one part. (Alone: a test of the whole sync may have a step waiting for a look.)
    fn look(s: &SentSlots, mem: &[[u32; 8]], out: &mut Looked) {
        let _alone = super::super::sync_tests::alone();
        let (copied, _) = s.copied_begin(32);
        // SAFETY: the one look there is.
        unsafe { s.look(&copied, 0, mem.len() as u32, mem.as_ptr() as u64, 32, out) };
        assert_eq!(out.unread, []);
    }

    #[test]
    fn a_look_crosses_blocks_tracks_transitions_and_skips_past_end() {
        let count = 1100u32;
        let s = SentSlots::new(count);
        let mut mem = vec![[0u32; 8]; count as usize + 6];
        let tag = crate::descriptor::VIEW_TAG;
        let start = mem.as_ptr() as u64;
        // Two blocks (the second starts at 1,024), and one slot past the end.
        mem[5] = [tag, 10, 1, 0, 0, 0, 0, 0];
        mem[1025] = [tag, 20, 2, 0, 0, 0, 0, 0];
        mem[1105] = [tag, 30, 3, 0, 0, 0, 0, 0];
        let mut out = Looked::default();
        look(&s, &mem, &mut out);
        assert_eq!(out.loose.iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), [(start + 5 * 32, [tag, 10, 1]), (start + 1025 * 32, [tag, 20, 2])]);
        assert!(out.loose[0].1 < out.loose[1].1);

        // Slot 5 lost its view: sent once to null it, then left out.
        mem[5] = [0; 8];
        for sent in [vec![(start + 5 * 32, [0, 0, 0])], vec![]] {
            out.loose.clear();
            look(&s, &mem, &mut out);
            assert_eq!(out.loose.iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), sent);
        }
    }

    #[test]
    fn a_slot_a_call_sent_is_sent_again_once() {
        let tag = crate::descriptor::VIEW_TAG;
        let mem = vec![[tag, 7, 1, 0, 0, 0, 0, 0]; 1100];
        let (s, start) = (SentSlots::new(1100), mem.as_ptr() as u64);
        look(&s, &mem, &mut Looked::default());
        // (The last one in a block, and a word, that the heap does not fill.)
        for slot in [3u32, 64, 1099] {
            let _alone = super::super::sync_tests::alone();
            s.send(slot, start + u64::from(slot) * 32);
        }
        for sent in [vec![3u64, 64, 1099], vec![]] {
            let mut out = Looked::default();
            look(&s, &mem, &mut out);
            assert_eq!(out.loose.iter().map(|l| (l.0 - start) / 32).collect::<Vec<_>>(), sent);
        }
    }

    /// The slots sent by `what`, with their words.
    fn sent(start: u64, what: impl FnOnce(&mut Looked)) -> Vec<(u64, [u32; 3])> {
        let mut out = Looked::default();
        what(&mut out);
        assert!(out.loose.is_sorted_by_key(|l| l.1));
        out.loose.iter().map(|l| ((l.0 - start) / 32, l.2)).collect()
    }

    /// A slot both marked and among those looked at goes out with them, once, whatever it holds; the marks beside them stay.
    #[test]
    fn a_marked_slot_goes_out_with_its_page() {
        let _alone = super::super::sync_tests::alone();
        let tag = crate::descriptor::VIEW_TAG;
        let mut mem = vec![[tag, 7, 1, 0, 0, 0, 0, 0]; 2048];
        // Slot 9 holds no view, and none was sent for it.
        mem[9] = [0; 8];
        let (s, start) = (SentSlots::new(2048), mem.as_ptr() as u64);
        // SAFETY: the one look there is.
        let look = |first: u32, count: u32| sent(start, |out| unsafe { s.look(&s.copied_begin(32).0, first, count, start, 32, out) });
        assert_eq!(look(0, 2048).len(), 2047);
        let mark = |slot: u32| {
            let _held = s.hold(slot);
            s.mark(slot);
        };
        // As they were, one of them empty; both sides of the ends of words, of the range and of a block.
        [9, 10, 63, 64, 1000, 1023, 1024, 1030, 2047].into_iter().for_each(mark);
        let (view, none) = ([tag, 7, 1], [0; 3]);
        assert_eq!(look(10, 1015), [(10, view), (63, view), (64, view), (1000, view), (1023, view), (1024, view)]);
        assert_eq!(look(10, 1015), []);
        assert_eq!(look(0, 10), [(9, none)]);
        assert_eq!(look(1025, 1023), [(1030, view), (2047, view)]);
        assert_eq!(look(0, 2048), []);
        // Changed since: once, with the words it has now. (Its neighbour changed too, and is not marked.)
        [70, 80].into_iter().for_each(mark);
        (mem[70], mem[71], mem[80]) = ([tag, 8, 1, 0, 0, 0, 0, 0], [tag, 9, 1, 0, 0, 0, 0, 0], [0; 8]);
        std::hint::black_box(&mem);
        assert_eq!(look(0, 1024), [(70, [tag, 8, 1]), (71, [tag, 9, 1]), (80, none)]);
        assert_eq!(look(0, 2048), []);
    }

    /// Of a block with a page that cannot be read, the marks on that page stay and the others go out with theirs.
    /// (The heap starts 20 slots into a page: each two neighbouring pages share a word of marks, parted at slots 108, 236 and 364.)
    #[test]
    fn marks_on_a_page_not_there_stay_and_no_others() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
        let _alone = super::super::sync_tests::alone();
        // SAFETY: a fresh allocation, never freed.
        let pages = unsafe { VirtualAlloc(std::ptr::null(), 16384, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut [u32; 8];
        assert!(!pages.is_null());
        // SAFETY: the allocation's 21st record.
        let at = unsafe { pages.add(20) };
        let (s, start, view) = (SentSlots::new(492), at as u64, [crate::descriptor::VIEW_TAG, 7, 1]);
        // SAFETY: the one look there is.
        let look = |unread: usize| sent(start, |out| { unsafe { s.look(&s.copied_begin(32).0, 0, 492, start, 32, out) }; assert_eq!(out.unread.len(), unread) });
        // On each of the four pages some the look knows, at both sides of the page's ends, and on the first and the last one it does not.
        // SAFETY: slots of the allocation.
        let write = |slot: u32| unsafe { at.add(slot as usize).write_volatile([view[0], 7, 1, 0, 0, 0, 0, 0]) };
        [3, 100, 110, 130, 230, 240, 350, 370].into_iter().for_each(write);
        assert_eq!(look(0).len(), 8);
        [5, 371].into_iter().for_each(write);
        [3u32, 5, 100, 110, 130, 230, 240, 350, 370, 371].into_iter().for_each(|slot| s.send(slot, start + u64::from(slot) * 32));
        let protect = |to: u32| {
            let mut old = 0;
            // SAFETY: the allocation's second page.
            assert_ne!(unsafe { VirtualProtect(pages.cast::<u8>().add(4096).cast(), 4096, to, &mut old) }, 0);
        };
        protect(PAGE_NOACCESS);
        // (Those new to the look come first.)
        assert_eq!(look(1), [5, 371, 3, 100, 240, 350, 370].map(|slot| (slot, view)));
        assert_eq!(look(1), []);
        protect(PAGE_READWRITE);
        assert_eq!(look(0), [110, 130, 230].map(|slot| (slot, view)));
        assert_eq!(look(0), []);
    }

    /// The same with records of 16 bytes (a heap of samplers), 256 on a page: the heap starts 40 slots into one, so the second
    /// page has slots 216 to 471.
    #[test]
    fn marks_of_16_byte_records_go_out_with_their_page() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
        let _alone = super::super::sync_tests::alone();
        // SAFETY: a fresh allocation, never freed.
        let pages = unsafe { VirtualAlloc(std::ptr::null(), 12288, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut [u32; 4];
        assert!(!pages.is_null());
        // SAFETY: the allocation's 41st record.
        let at = unsafe { pages.add(40) };
        let (s, start, view) = (SentSlots::new(728), at as u64, [crate::descriptor::VIEW_TAG, 7, 1]);
        let look = |unread: usize| {
            let mut out = Looked::default();
            // SAFETY: the one look there is.
            unsafe { s.look(&s.copied_begin(16).0, 0, 728, start, 16, &mut out) };
            assert_eq!(out.unread.len(), unread);
            assert!(out.loose.is_sorted_by_key(|l| l.1));
            out.loose.iter().map(|l| ((l.0 - start) / 16, l.2)).collect::<Vec<_>>()
        };
        let marked = [3u32, 215, 216, 300, 471, 472, 727];
        for slot in marked {
            // SAFETY: a slot of the allocation.
            unsafe { at.add(slot as usize).write_volatile([view[0], 7, 1, 0]) };
        }
        assert_eq!(look(0).len(), 7);
        marked.into_iter().for_each(|slot| s.send(slot, start + u64::from(slot) * 16));
        let protect = |to: u32| {
            let mut old = 0;
            // SAFETY: the allocation's second page.
            assert_ne!(unsafe { VirtualProtect(pages.cast::<u8>().add(4096).cast(), 4096, to, &mut old) }, 0);
        };
        protect(PAGE_NOACCESS);
        assert_eq!(look(1), [3, 215, 472, 727].map(|slot| (slot, view)));
        protect(PAGE_READWRITE);
        assert_eq!(look(0), [216, 300, 471].map(|slot| (slot, view)));
        assert_eq!(look(0), []);
    }

    /// A marked slot that cannot be read stays marked, and is sent once it can, though it holds no view by then.
    #[test]
    fn a_marked_slot_not_there_for_one_round_is_sent_later() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
        let _alone = super::super::sync_tests::alone();
        // SAFETY: a fresh allocation, never freed.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as *mut [u32; 8];
        assert!(!at.is_null());
        let (s, start) = (SentSlots::new(128), at as u64);
        let protect = |to: u32| {
            let mut old = 0;
            // SAFETY: the allocation.
            assert_ne!(unsafe { VirtualProtect(at.cast(), 4096, to, &mut old) }, 0);
        };
        // SAFETY: slot 3 of the allocation.
        unsafe { at.add(3).write_volatile([crate::descriptor::VIEW_TAG, 7, 1, 0, 0, 0, 0, 0]) };
        s.send(3, start + 3 * 32);
        // SAFETY: as above.
        unsafe { at.add(3).write_volatile([0; 8]) };
        for (access, sent, unread) in [(PAGE_NOACCESS, vec![], 1), (PAGE_READWRITE, vec![(start + 3 * 32, [0; 3])], 0), (PAGE_READWRITE, vec![], 0)] {
            protect(access);
            let mut out = Looked::default();
            // SAFETY: the one look there is.
            unsafe { s.look(&s.copied_begin(32).0, 0, 128, start, 32, &mut out) };
            assert_eq!((out.loose.iter().map(|l| (l.0, l.2)).collect::<Vec<_>>(), out.unread.len()), (sent, unread));
        }
    }

    /// Two calls at once mark slots that share a word: both marks stay.
    /// (Which of two reads of a slot has the higher number: `sync_tests`.)
    #[test]
    fn of_two_marks_made_at_once_none_is_lost() {
        use super::super::sync_tests::{join, meanwhile, pause};
        let _alone = super::super::sync_tests::alone();
        let mem = vec![[crate::descriptor::VIEW_TAG, 1, 1, 0, 0, 0, 0, 0]; 64];
        let (s, start) = (std::sync::Arc::new(SentSlots::new(64)), mem.as_ptr() as u64);
        let look = |first: u32, count: u32| {
            // SAFETY: the one look there is.
            let sent = sent(start, |out| unsafe { s.look(&s.copied_begin(32).0, first, count, start, 32, out) });
            sent.into_iter().map(|(slot, _)| slot).collect::<Vec<_>>()
        };
        assert_eq!(look(0, 64).len(), 64);
        let of_the_other = s.clone();
        let other = meanwhile(pause::MARKING, move || of_the_other.send(4, start + 4 * 32));
        s.send(3, start + 3 * 32);
        join(other);
        assert_eq!((look(0, 4), look(4, 1), look(0, 64)), (vec![3], vec![4], vec![]));
    }

    /// A call marks a slot while a look takes the mark of another that shares its word: the first stays, the second does
    /// not come back.
    #[test]
    fn a_mark_made_beside_one_being_taken_stays_alone() {
        use super::super::sync_tests::{join, meanwhile, pause};
        let _alone = super::super::sync_tests::alone();
        // (None of the slots holds a view but the two; the look below knows them.)
        let mut mem = vec![[0u32; 8]; 64];
        (mem[3], mem[40]) = ([crate::descriptor::VIEW_TAG, 1, 1, 0, 0, 0, 0, 0], [crate::descriptor::VIEW_TAG, 2, 1, 0, 0, 0, 0, 0]);
        let (s, start) = (std::sync::Arc::new(SentSlots::new(64)), mem.as_ptr() as u64);
        let look = move |s: &SentSlots, first: u32, count: u32| {
            let mut out = Looked::default();
            // SAFETY: no other look beside it.
            unsafe { s.look(&s.copied_begin(32).0, first, count, start, 32, &mut out) };
            out.loose.iter().map(|l| (l.0 - start) / 32).collect::<Vec<_>>()
        };
        assert_eq!(look(&s, 0, 64), [3, 40]);
        s.send(3, start + 3 * 32);
        let of_the_look = s.clone();
        let other = meanwhile(pause::MARKING, move || assert_eq!(look(&of_the_look, 0, 10), [3]));
        s.send(40, start + 40 * 32);
        join(other);
        assert_eq!(look(&s, 0, 64), [40]);
    }
}
