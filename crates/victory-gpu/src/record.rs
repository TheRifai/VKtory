//! The title's GPU calls as events for vkback live (Windows builds; `crate::vklive`
//! hands them to the unix side). The format is vicrec's (`greenfield/vicrec`, `VICREC02`): an
//! event is its kind (u8), its sequence number (u64: one order across all threads), the length
//! of its payload (u32) and the payload. Little-endian throughout. A call's payload is the entry
//! it called (u16), the object it was called on (u64), then its arguments in order: integers
//! and floats at their own size, an object or an address as u64, memory as its length (u32) and
//! bytes (a null pointer is length `u32::MAX`).
//!
//! A list call and the descriptor slots it reads are one unit: the slots' words (one `SLOTS`
//! event, 20 bytes a slot) come right before the call, with no other thread's event between. A
//! list call that names render targets or depth (Targets, ClearRtv, ClearDsv) also carries their
//! 40-byte records (MEMORY events) as it read them, between the slots and the call. A list's units
//! gather with the list ([`PIECE`]) and go out in order, the last when it is closed: each on its
//! own took the event buffer's lock 60,000 times a frame on five threads. So a list call's number
//! is not its own but that of the last event before it, which places it in the lives of the
//! objects it names. Slots read outside a list call (made by index: at creations and when the heaps catch up before a
//! submission) go right before the next Execute, the latest words of each slot.
//! (Captures to a file, `VICTORY_RECORD`, and their replay tools are gone.)

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[path = "../../../greenfield/vicrec/src/wire.rs"]
mod wire;
pub use wire::*;

/// One argument as it goes into the file.
pub(crate) trait Arg {
    fn put(&self, out: &mut Vec<u8>);
}

macro_rules! plain_arg {
    ($($t:ty),*) => {$(
        impl Arg for $t {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
        }
    )*};
}
plain_arg!(u8, u16, u32, i32, u64, i64, usize, f32);

impl<T> Arg for *const T {
    fn put(&self, out: &mut Vec<u8>) {
        (*self as u64).put(out);
    }
}

impl<T> Arg for *mut T {
    fn put(&self, out: &mut Vec<u8>) {
        (*self as u64).put(out);
    }
}

/// Memory a pointer argument names: `len` bytes at `ptr` (null: none).
pub(crate) struct Bytes(pub *const u8, pub usize);

impl Bytes {
    /// `count` elements of `T` at `ptr`.
    pub(crate) fn of<T>(ptr: *const T, count: usize) -> Bytes {
        Bytes(ptr.cast(), count * size_of::<T>())
    }
}

impl Arg for Bytes {
    fn put(&self, out: &mut Vec<u8>) {
        if self.0.is_null() {
            u32::MAX.put(out);
            return;
        }
        let len = u32::try_from(self.1).unwrap_or(u32::MAX - 1);
        len.put(out);
        // SAFETY: the title passes `len` readable bytes with the pointer
        // (the method itself reads them right after).
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(self.0, len as usize) });
    }
}



static SEQUENCE: AtomicU64 = AtomicU64::new(0);




/// Whether calls are taken (always: they go to vkback live).
pub(crate) fn taking() -> bool {
    true
}

/// A list's calls go to the others when this much has gathered: often enough that vkback's list stage works beside the
/// recording, and one lock for some hundred calls.
const PIECE: usize = 16 << 10;

/// One whole event of a list's, numbered as the last one written (the module's notes).
fn list_event(out: &mut Vec<u8>, kind: u8, payload: impl FnOnce(&mut Vec<u8>)) {
    let at = out.len();
    out.push(kind);
    out.extend_from_slice(&SEQUENCE.load(Relaxed).saturating_sub(1).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    payload(out);
    let len = (out.len() - at - 13) as u32;
    out[at + 9..at + 13].copy_from_slice(&len.to_le_bytes());
}

fn write(kind: u8, payload: &[u8]) {
    write_all(&[(kind, payload)]);
}

/// Events written together: no other thread's event comes between them.
fn write_all(events: &[(u8, &[u8])]) {
    crate::vklive::write(events, &SEQUENCE);
}

/// A queue call (not a list's) recorded; `then` gets its sequence number under the event buffer's
/// lock, before the renderer can see it (`crate::maporder`).
pub(crate) fn record_queue_call_then(entry: Entry, this: *const (), args: &[&dyn Arg], then: &mut dyn FnMut(u64)) {
    debug_assert!(entry as u16 >= Entry::Execute as u16 && entry != Entry::Execute);
    let mut payload = Vec::with_capacity(64);
    (entry as u16).put(&mut payload);
    (this as u64).put(&mut payload);
    for a in args {
        a.put(&mut payload);
    }
    crate::vklive::write_then(&[(CALL, &payload)], &SEQUENCE, Some(then));
}

/// The list calls open on this thread, the slots they read, and what this thread knows of their list.
pub(crate) struct Open {
    depth: u32,
    /// The list of the outermost call.
    list: u64,
    /// The outermost call with those it made through other wrapped entries, in order: whole events.
    calls: Vec<u8>,
    /// Whether one of them closes the list.
    closes: bool,
    /// The slots read meanwhile, 20 bytes each ([`append_slot`]).
    slots: Vec<u8>,
    /// The target records the calls read ([`target`]), 48-byte MEMORY payloads.
    targets: Vec<u8>,
    /// The slot-read dedupe: the list this thread records, and the words of the dedupable slots it has sent for it since
    /// (cleared when the thread records another list, at a reset and a close). Within one list vkback replays the calls in
    /// this order, so a repeat changes nothing there.
    sent_for: u64,
    sent: crate::hash::Map<u64, [u32; 3]>,
    /// Left-out reads go out marked (`VICTORY_VKBACK_DEDUPE=check`).
    check: bool,
    /// An emptied buffer for the next list's calls.
    spare: Vec<u8>,
    /// Not in [`COUNTS`] yet.
    counts: [u64; COUNTED],
}

impl Default for Open {
    fn default() -> Self {
        Open {
            depth: 0,
            list: 0,
            calls: Vec::new(),
            closes: false,
            slots: Vec::new(),
            targets: Vec::new(),
            sent_for: 0,
            sent: Default::default(),
            check: *crate::switch::VKBACK_DEDUPE.get(),
            spare: Vec::new(),
            counts: [0; COUNTED],
        }
    }
}

impl Open {
    /// A descriptor slot the open call reads. Whether a repeat of it may be left out.
    pub(crate) fn slot(&mut self, handle: u64, words: [u32; 3]) -> bool {
        use std::collections::hash_map::Entry::{Occupied, Vacant};
        debug_assert!(self.depth > 0);
        if self.sent_for != self.list {
            self.sent_for = self.list;
            self.sent.clear();
        }
        let dedupable = match self.sent.entry(handle) {
            Occupied(sent) if *sent.get() == words => {
                self.left_out(1, std::iter::once((handle, words)));
                return true;
            }
            Occupied(mut sent) => {
                let yes = crate::descriptor::slot_dedupable(words);
                if yes {
                    sent.insert(words);
                } else {
                    sent.remove();
                }
                yes
            }
            Vacant(free) => {
                let yes = crate::descriptor::slot_dedupable(words);
                if yes {
                    free.insert(words);
                }
                yes
            }
        };
        append_slot(&mut self.slots, handle, words);
        dedupable
    }

    /// Reads left out, `n` of them: counted, and in `VICTORY_VKBACK_DEDUPE=check` sent marked for vkback to verify.
    pub(crate) fn left_out(&mut self, n: u64, reads: impl Iterator<Item = (u64, [u32; 3])>) {
        self.counts[LEFT_OUT] += n;
        if self.check {
            reads.for_each(|(handle, words)| append_slot(&mut self.slots, handle | DEDUPED, words));
        }
    }

    /// The finished unit behind its list's others in `out`.
    fn unit(&mut self, out: &mut Vec<u8>) {
        if !self.slots.is_empty() {
            list_event(out, SLOTS, |b| b.extend_from_slice(&self.slots));
            self.slots.clear();
        }
        for target in self.targets.chunks_exact(48) {
            list_event(out, MEMORY, |b| b.extend_from_slice(target));
        }
        self.targets.clear();
        out.extend_from_slice(&self.calls);
        self.calls.clear();
    }
}

thread_local! {
    static OPEN: std::cell::RefCell<Open> = std::cell::RefCell::new(Open::default());
}

/// The list call open on this thread ([`call!`]), for all the slots it reads at once.
pub(crate) fn open(f: impl FnOnce(&mut Open)) {
    OPEN.with(|o| f(&mut o.borrow_mut()));
}

/// What recording threads count, each for itself until its next calls go out: at every draw they would wait for one
/// another's cache lines. Draws (mesh and indirect ones too) and dispatches recorded, those of each that read their slots, and
/// slot reads left out (all logged).
static COUNTS: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];
const COUNTED: usize = 5;
pub(crate) const DRAWS: usize = 0;
pub(crate) const DISPATCHES: usize = 1;
pub(crate) const DRAWN: usize = 2;
pub(crate) const DISPATCHED: usize = 3;
pub(crate) const LEFT_OUT: usize = 4;

pub(crate) fn count(what: usize) {
    open(|o| o.counts[what] += 1);
}

pub(crate) fn counted(what: usize) -> u64 {
    COUNTS[what].load(Relaxed)
}

/// Appends one 20-byte slot read (`handle`, three descriptor words) to `out`.
fn append_slot(out: &mut Vec<u8>, handle: u64, words: [u32; 3]) {
    out.extend_from_slice(&handle.to_le_bytes());
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

/// The check mark on a left-out slot read's address (`VICTORY_VKBACK_DEDUPE=check`).
pub const DEDUPED: u64 = 1 << 63;

/// A list call running (made by [`call!`]): when the outermost on the
/// thread returns, it and the slots read meanwhile go to its list's others
/// as one unit, and those out with it if they are enough or it closes the list.
pub(crate) struct Unit(());

impl Drop for Unit {
    fn drop(&mut self) {
        let piece = OPEN.with(|o| {
            let o = &mut *o.borrow_mut();
            o.depth -= 1;
            if o.depth > 0 {
                return None;
            }
            let closes = std::mem::take(&mut o.closes);
            crate::list::with_calls(o.list as crate::object::This, |calls| {
                if calls.capacity() == 0 {
                    *calls = std::mem::take(&mut o.spare);
                }
                o.unit(calls);
                (closes || calls.len() >= PIECE).then(|| std::mem::take(calls))
            })
        });
        let Some(mut piece) = piece else { return };
        crate::vklive::append(&piece);
        piece.clear();
        open(|o| {
            o.spare = piece;
            for (all, n) in COUNTS.iter().zip(&mut o.counts) {
                if *n > 0 {
                    all.fetch_add(std::mem::take(n), Relaxed);
                }
            }
        });
    }
}

/// Records a call of `entry` on `this` with `args` (built by [`call!`]).
/// A list call opens a [`Unit`], finished when it drops; queue and device
/// calls are written at once.
pub(crate) fn record_call(entry: Entry, this: *const (), args: &[&dyn Arg]) -> Option<Unit> {
    let put = |out: &mut Vec<u8>| {
        (entry as u16).put(out);
        (this as u64).put(out);
        args.iter().for_each(|a| a.put(out));
    };
    if (entry as u16) < Entry::Execute as u16 {
        open(|o| {
            if o.depth == 0 {
                o.list = this as u64;
            }
            o.depth += 1;
            if matches!(entry, Entry::ListReset | Entry::ListClose) && o.sent_for == this as u64 {
                o.sent_for = 0;
                o.sent.clear();
            }
            o.closes |= entry == Entry::ListClose;
            list_event(&mut o.calls, CALL, put);
        });
        return Some(Unit(()));
    }
    let mut payload = Vec::with_capacity(64);
    put(&mut payload);
    if entry == Entry::Execute {
        // The slots made by index since the last submission, right before it (one unit). Taken
        // and written as one step: of two Executes at once, the one that took a slot's older
        // words would otherwise be free to write them after the other's newer ones, and a slot
        // that does not change again would stay so. Let go as soon as the events stand in the
        // buffer, before they are handed over.
        static TAKEN: Mutex<()> = Mutex::new(());
        let mut taken = Some(TAKEN.lock().unwrap_or_else(|e| e.into_inner()));
        let loose = take_loose();
        #[cfg(test)]
        crate::descriptor::sync_tests::pause::here(crate::descriptor::sync_tests::pause::TAKEN);
        let events = [(SLOTS, loose.as_slice()), (CALL, &payload)];
        let events = if loose.is_empty() { &events[1..] } else { &events[..] };
        crate::vklive::write_then(events, &SEQUENCE, Some(&mut |_| drop(taken.take())));
        return None;
    }
    write(CALL, &payload);
    None
}

/// Live (`VICTORY_VKBACK`): a change of victory-gpu's view table, sent while the caller holds
/// the table's lock, so the event stream's order is the table's: the renderer applies them in
/// order and resolves a slot's words as `descriptor::view_at` does at that point.
pub(crate) fn view_table(entry: Entry, args: &[&dyn Arg]) {
    let _ = record_call(entry, std::ptr::null(), args);
}

/// Records a call when recording (or keeps it for the window's start, the
/// frame before): `record::call!(Entry::Draw, this, a, b)`.
/// The unit lives to the end of the calling function, so the slots the
/// call reads go with it.
macro_rules! call {
    ($entry:expr, $this:expr $(, $arg:expr)* $(,)?) => {
        let _record_unit = if $crate::record::taking() {
            $crate::record::record_call($entry, $this as *const (), &[$(&$arg as &dyn $crate::record::Arg),*])
        } else {
            None
        };
    };
}
pub(crate) use call;

/// At each present, after the frame count went up: marks the frame's end and hands the
/// buffered events to vkback.
pub(crate) fn at_present(frame: u64) {
    write(FRAME, &frame.to_le_bytes());
    crate::vklive::flush();
}



/// Recording a creation: made at the start of a creation method, written
/// when it returns (dropped), with the object it handed out through `out`.
/// Only the outermost creation on a thread is recorded: methods that forward
/// to another creation method (`create_committed3` to `create_committed`,
/// queue `create_x` to `create`) would otherwise write the inner record with
/// the noted addresses and then the outer one, for the same object, with
/// none; readers keep the last record, so the object lost its address
/// (textures-5: the hair's width table, a 64x320 R32_FLOAT texture
/// uploaded from a `CreateCommittedResource3` buffer every frame, stayed
/// zero in vkback).
pub(crate) struct Creation {
    payload: Vec<u8>,
    out: *const *const (),
}

thread_local! {
    /// Whether a recorded creation is open on this thread ([`Creation`]).
    static CREATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Creation {
    pub(crate) fn new(entry: Entry, this: *const (), args: &[&dyn Arg], out: *const *const ()) -> Option<Creation> {
        if CREATING.with(|c| c.replace(true)) {
            return None;
        }
        // Addresses left from a creation that recorded nothing.
        let _ = take_noted();
        let mut payload = Vec::with_capacity(96);
        (entry as u16).put(&mut payload);
        (this as u64).put(&mut payload);
        for a in args {
            a.put(&mut payload);
        }
        Some(Creation { payload, out })
    }
}

impl Drop for Creation {
    fn drop(&mut self) {
        CREATING.with(|c| c.set(false));
        // SAFETY: the method's own out pointer, written before it returned.
        let made = if self.out.is_null() { 0 } else { (unsafe { self.out.read() }) as u64 };
        let addresses = take_noted();
        let mut full = Vec::with_capacity(self.payload.len() + 16 + 8 * addresses.len());
        full.extend_from_slice(&self.payload[..10]);
        made.put(&mut full);
        (addresses.len() as u32).put(&mut full);
        for a in &addresses {
            a.put(&mut full);
        }
        full.extend_from_slice(&self.payload[10..]);
        write(CREATE, &full);
    }
}

/// Records a creation: `let _c = record::creation!(Entry::X, this, out, args...)`.
macro_rules! creation {
    ($entry:expr, $this:expr, $out:expr $(, $arg:expr)* $(,)?) => {
        $crate::record::Creation::new($entry, $this as *const (), &[$(&$arg as &dyn $crate::record::Arg),*], $out as *const *const ())
    };
}
pub(crate) use creation;

/// An object's last reference went.
pub(crate) fn gone(object: *const ()) {
    write(GONE, &(object as u64).to_le_bytes());
}

/// Bytes of a D3D12 barrier by its group's type (global, texture, buffer);
/// the console's layouts are taken to be the PC's. A group is its type
/// (u32), its barrier count (u32) and a pointer to its barriers. Texture
/// barriers name their resource at byte 24, buffer barriers at byte 16.
pub(crate) const BARRIER_SIZES: [usize; 3] = [16, 64, 40];

/// Records `BarrierGroups(count, groups)` with the groups and each group's
/// barriers (`Entry::BarrierGroupsFull`; a group of an unknown type is
/// recorded without its barriers).
pub(crate) fn barrier_groups(list: *const (), count: u32, groups: *const u8) {
    const GROUP: usize = 16;
    let n = if groups.is_null() { 0 } else { count as usize };
    let groups_bytes = Bytes(groups, n * GROUP);
    let inner: Vec<Bytes> = (0..n)
        .map(|i| {
            // SAFETY: the title passes `count` groups.
            let (kind, barriers, at) = unsafe {
                let g = groups.add(i * GROUP);
                (g.cast::<u32>().read_unaligned(), g.add(4).cast::<u32>().read_unaligned(), g.add(8).cast::<*const u8>().read_unaligned())
            };
            match BARRIER_SIZES.get(kind as usize) {
                Some(&size) if barriers < 1 << 16 && !at.is_null() => Bytes(at, size * barriers as usize),
                _ => Bytes(std::ptr::null(), 0),
            }
        })
        .collect();
    let mut args: Vec<&dyn Arg> = vec![&count, &groups_bytes];
    args.extend(inner.iter().map(|b| b as &dyn Arg));
    record_call(Entry::BarrierGroupsFull, list, &args);
}

/// An upload block handed to a list while recording: the call, with the
/// address it returned.
pub(crate) fn upload_given(list: *const (), size: u64, alignment: u64, at: u64) {
    call!(Entry::AllocateUpload, list, size, alignment, at);
}



// Memory the title sees addresses of, at the same addresses in record and
// replay: an arena at a fixed base (below 1 TiB, which views of placed
// memory need, and far above where the title's reservations start), used
// only when recording or replaying. Recording notes each address handed
// out (`noted`); a replay hands out exactly those (`placing`).











thread_local! {
    /// Recording: addresses handed out during the creation call being made
    /// on this thread. Replaying: the addresses to hand out.
    static ADDRESSES: std::cell::RefCell<std::collections::VecDeque<u64>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// Recording: notes an address handed out for the current creation.
pub(crate) fn noted(at: u64) {
    ADDRESSES.with(|a| a.borrow_mut().push_back(at));
}

/// Recording: the addresses noted since the last call (taken).
pub(crate) fn take_noted() -> Vec<u64> {
    ADDRESSES.with(|a| a.borrow_mut().drain(..).collect())
}





/// Records the words of a descriptor slot read while a command is being
/// recorded (`draw::State::bind`, `descriptor` mirrors): with the list call open on this
/// thread (before the window too), else at once inside the window.
pub(crate) fn slot(handle: u64, words: [u32; 3]) {
    let held = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let held = o.depth > 0;
        if held {
            o.slot(handle, words);
        }
        held
    });
    if held {
        return;
    }
    // Slots read outside a list call (made by index: creations, the heaps' resync before a
    // submission) go with the next Execute, the latest words of each.
    // (Numbered here, so "the latest" is the last read whichever way it got into the list.)
    let entry = (handle, LOOSE_READS.fetch_add(1, Relaxed), words);
    LOOSE.lock().unwrap_or_else(|e| e.into_inner()).push(entry);
}

/// Live: the render target or depth record at `handle` (40 bytes, `descriptor::RtvRecord`) as
/// the list call open on this thread reads it, sent with the call: the D3D12 path reads it at
/// the call, and the title writes other records into the slot by the time vkback runs the list.
pub(crate) fn target(handle: u64) {
    if handle == 0 {
        return;
    }
    let mut payload = [0u8; 48];
    payload[..8].copy_from_slice(&handle.to_le_bytes());
    // SAFETY: the handle is a render target or depth slot the title passes (128 bytes).
    let record = unsafe { (handle as *const [u8; 40]).read_unaligned() };
    payload[8..].copy_from_slice(&record);
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        if o.depth > 0 {
            o.targets.extend_from_slice(&payload);
        }
    });
}

/// Live: slots read outside a list call since the last Execute ([`slot`]): (handle, the read's
/// number, words). [`take_loose`] sorts them by handle and keeps the latest words of each.
///
/// A list, not a map by handle as it was: the heap sync's jobs (`descriptor::sync_heaps`, on the
/// submitting thread and the `victory-records` threads) put ~96,000 slots a frame in here, one
/// lock and one tree insert each from four threads at once. That was the "making" of the sync
/// line, 27.6 ms a frame of the title's submitting thread before its Executes went out
/// (cpu-perf-1, 2026-11-28; heapsync-loose.patch, landed by prison30 2026-11-29). Appending is a
/// copy; the order and the latest-wins rule are made once, where the slots are taken.
static LOOSE: Mutex<Vec<Loose>> = Mutex::new(Vec::new());
pub(crate) type Loose = (u64, u64, [u32; 3]);
/// Loose slot reads so far: each one's number says which of two reads of a slot came last.
static LOOSE_READS: AtomicU64 = AtomicU64::new(0);

/// Reserves `count` consecutive sequence numbers for loose slot reads.
pub(crate) fn reserve_loose_seq(count: u64) -> u64 {
    LOOSE_READS.fetch_add(count, Relaxed)
}

/// Appends batches of loose slots under a single `LOOSE` lock.
pub(crate) fn extend_loose(batches: &[Vec<Loose>]) {
    let total: usize = batches.iter().map(Vec::len).sum();
    if total == 0 {
        return;
    }
    let mut loose = LOOSE.lock().unwrap_or_else(|e| e.into_inner());
    loose.reserve(total);
    for b in batches {
        loose.extend_from_slice(b);
    }
}

/// The loose slots packed in handle order as a `SLOTS` payload, keeping the latest words of each.
fn pack_loose(mut slots: Vec<Loose>) -> Vec<u8> {
    if slots.is_empty() {
        return Vec::new();
    }
    if slots.windows(2).all(|w| w[0].0 < w[1].0) {
        let mut out = Vec::with_capacity(slots.len() * 20);
        for (handle, _, words) in slots {
            append_slot(&mut out, handle, words);
        }
        return out;
    }
    slots.sort_unstable_by_key(|s| (s.0, s.1));
    let mut out = Vec::with_capacity(slots.len() * 20);
    let mut cur = (slots[0].0, slots[0].2);
    for (handle, _, words) in slots.into_iter().skip(1) {
        if handle == cur.0 {
            cur.1 = words;
        } else {
            append_slot(&mut out, cur.0, cur.1);
            cur = (handle, words);
        }
    }
    append_slot(&mut out, cur.0, cur.1);
    out
}

/// Live: the slots of [`LOOSE`] as a packed `SLOTS` payload (taken).
fn take_loose() -> Vec<u8> {
    let taken = std::mem::take(&mut *LOOSE.lock().unwrap_or_else(|e| e.into_inner()));
    pack_loose(taken)
}








#[cfg(test)]
mod loose_tests {
    use super::pack_loose;

    fn decode(bytes: &[u8]) -> Vec<(u64, [u32; 3])> {
        bytes
            .chunks_exact(20)
            .map(|c| {
                let h = u64::from_le_bytes(c[..8].try_into().unwrap());
                let w = |i: usize| u32::from_le_bytes(c[8 + 4 * i..12 + 4 * i].try_into().unwrap());
                (h, [w(0), w(1), w(2)])
            })
            .collect()
    }

    /// The loose slots go out by handle, each with the words of its last read, whatever order the
    /// jobs' buffers landed in.
    #[test]
    fn the_latest_read_of_a_slot_wins_whatever_the_landing_order() {
        let a = [1, 0, 0];
        let b = [2, 0, 0];
        let c = [3, 0, 0];
        // Read 7 of slot 0x20 came after read 3, but its buffer landed first.
        let landed = vec![(0x20, 7, b), (0x40, 5, c), (0x20, 3, a), (0x10, 9, a)];
        let packed = pack_loose(landed);
        assert_eq!(decode(&packed), vec![(0x10, a), (0x20, b), (0x40, c)]);
        // Strictly-increasing handle fast path matches sorted output byte-for-byte.
        let fast = pack_loose(vec![(0x10, 1, a), (0x20, 2, b), (0x40, 3, c)]);
        assert_eq!(fast, packed);
        assert!(pack_loose(vec![]).is_empty());
    }
}
