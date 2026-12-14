//! The records of a heap as the heaps' sync last saw them (`descriptor::sync`, `sent`): which
//! slots the title changed since.

use std::sync::Mutex;

/// The records of a heap as they were last seen, and what of it is still to be looked at.
#[derive(Default)]
pub(crate) struct Seen {
    records: Vec<u8>,
    /// Ranges of title memory whose writes were taken but which could not be read then.
    unread: Vec<(usize, usize)>,
}

/// The records last seen of a heap, held ([`super::sent::SentSlots::copied_begin`]).
pub(crate) struct Copied<'a> {
    at: *mut u8,
    len: usize,
    step: usize,
    held: std::sync::MutexGuard<'a, Seen>,
}

/// Room for [`Copied::read`], one for each thread that reads.
#[derive(Default)]
pub(crate) struct Room {
    bytes: Vec<u8>,
    bits: Vec<u64>,
    /// Nanoseconds spent copying records out before they were compared, since it was last asked.
    pub(crate) copying: u64,
}

// SAFETY: the bytes are reached through the unsafe methods alone, whose callers take slots apart
// from one another; the guard is touched only by `leave_unread`, which takes the whole of this and
// so stays with the thread that has it.
unsafe impl Sync for Copied<'_> {}

impl<'a> Copied<'a> {
    /// The records last seen of `count` slots of `step` bytes each, kept in `seen`
    /// (made on first use), held until dropped; and the ranges the rounds before left over
    /// ([`Copied::leave_unread`]), for this one to look at.
    pub(crate) fn of(seen: &'a Mutex<Seen>, count: u32, step: usize) -> (Self, Vec<(usize, usize)>) {
        let mut held = seen.lock().unwrap_or_else(|e| e.into_inner());
        if held.records.is_empty() {
            // Nothing there: a slot never looked at that holds nothing is
            // as it was.
            held.records.resize(count as usize * step, 0);
        }
        let unread = std::mem::take(&mut held.unread);
        // Last: while `at` is in use nothing may borrow what the guard holds.
        let (at, len) = (held.records.as_mut_ptr(), held.records.len());
        (Copied { at, len, step, held }, unread)
    }

    /// Done with the records. Ranges whose writes were taken and which could not be read: the next
    /// round looks at them.
    pub(crate) fn leave_unread(mut self, ranges: Vec<(usize, usize)>) {
        self.held.unread = ranges;
    }

    /// Reads the `count` records of title memory at `title` (slot `first` on), each once. Those
    /// that are not the ones last seen go into `changed`, and what was read of them is what was
    /// last seen from here on. False when a page of them could not be read: then those before it
    /// may be done, the others stay as last seen.
    ///
    /// # Safety
    /// No other call beside this one has any of these slots. `title` is title memory (read by a
    /// copy that fails where a page is not there).
    pub(crate) unsafe fn read(&self, first: u32, title: usize, count: usize, room: &mut Room, changed: &mut Vec<u32>) -> bool {
        if self.step == 32 && crate::safecopy::on() {
            // Where they are, compared as they are read.
            // SAFETY: the caller's.
            return unsafe { self.changes_in_place(first, title as *const u8, count, &mut room.bits, changed) };
        }
        // Into a copy first (`safecopy`'s, or the kernel's with `VICTORY_SAFE_COPY=0`): it fails as a
        // whole where a page is not there.
        let began = std::time::Instant::now();
        room.bytes.resize(count * self.step, 0);
        let whole = crate::safecopy::read_into(title as *const u8, &mut room.bytes);
        room.copying += began.elapsed().as_nanos() as u64;
        if !whole {
            return false;
        }
        // SAFETY: the caller's.
        unsafe { self.changes(first, &room.bytes, changed) };
        true
    }

    /// The first three words of slot `index`'s record as last seen: what vkback is told of it.
    ///
    /// # Safety
    /// As [`Copied::read`].
    pub(crate) unsafe fn words(&self, index: u32) -> [u32; 3] {
        // SAFETY: the caller's.
        let record = unsafe { self.seen(index, 1) };
        std::array::from_fn(|i| record.get(4 * i..4 * i + 4).map_or(0, |w| u32::from_le_bytes(w.try_into().unwrap())))
    }

    /// The slots of `records` (as the title has them now, from slot `first`
    /// on) that are not the ones last seen, which they are from here on.
    /// (`records`: as the caller copied them out, by a copy that fails where a
    /// page is not there: the title unmaps heap pages too.)
    ///
    /// # Safety
    /// No other call beside this one has any of these slots.
    unsafe fn changes(&self, first: u32, records: &[u8], out: &mut Vec<u32>) {
        let at = first as usize * self.step;
        let end = (at + records.len()).min(self.len);
        if at >= end {
            return;
        }
        // SAFETY: within the records held; the caller's slots alone.
        let last = unsafe { std::slice::from_raw_parts_mut(self.at.add(at), end - at) };
        changed_records(last, &records[..end - at], self.step, first, out);
    }

    /// As [`Copied::changes`] for the `count` records of title memory at
    /// `title` (slot `first` on), 32 bytes each, read where they are, each
    /// once ([`crate::safecopy::changed`]); `bits` is room. False when a page
    /// of them could not be read: those before it are done, the others
    /// stay as last seen.
    ///
    /// # Safety
    /// As [`Copied::changes`]; `title` is title memory (read by a copy that
    /// fails where a page is not there).
    unsafe fn changes_in_place(&self, first: u32, title: *const u8, count: usize, bits: &mut Vec<u64>, out: &mut Vec<u32>) -> bool {
        let at = first as usize * self.step;
        let count = count.min(self.len.saturating_sub(at) / 32);
        if self.step != 32 || count == 0 {
            return true;
        }
        bits.clear();
        bits.resize(count.div_ceil(64), 0);
        // SAFETY: within the records held; the caller's slots alone.
        let whole = unsafe { crate::safecopy::changed(title, self.at.add(at), count, bits) };
        for (n, &word) in bits.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                out.push(first + (n * 64) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        whole
    }

    /// The `count` records last seen from slot `first` on (fewer where the
    /// heap ends).
    ///
    /// # Safety
    /// As [`Copied::changes`]: no other call beside this one has any of
    /// these slots.
    unsafe fn seen(&self, first: u32, count: usize) -> &[u8] {
        let at = (first as usize * self.step).min(self.len);
        let len = (count * self.step).min(self.len - at);
        // SAFETY: within the records held; the caller's slots alone.
        unsafe { std::slice::from_raw_parts(self.at.add(at), len) }
    }
}

/// The records (`step` bytes each, the first is slot `first`) that differ
/// between `last` and `records` (of one length) go into `out` and `last`.
/// Most of a changed page is as it was: it is looked at sixteen records at a
/// time.
fn changed_records(last: &mut [u8], records: &[u8], step: usize, first: u32, out: &mut Vec<u32>) {
    const AT_A_TIME: usize = 16;
    let block = AT_A_TIME * step;
    for (b, (old, new)) in last.chunks_mut(block).zip(records.chunks(block)).enumerate() {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.chunks_exact_mut(step).zip(new.chunks_exact(step)).enumerate() {
            if old != new {
                old.copy_from_slice(new);
                out.push(first + (b * AT_A_TIME + n) as u32);
            }
        }
    }
}

#[cfg(test)]
mod changed_records_tests {
    use super::changed_records;

    #[test]
    fn changed_records_are_those_that_differ_one_by_one() {
        for (step, count) in [(32usize, 128usize), (32, 2048), (16, 77), (32, 5), (32, 17)] {
            let mut seed = 7u64;
            let mut random = move || {
                seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                (seed >> 33) as usize
            };
            let mut last: Vec<u8> = (0..step * count).map(|_| random() as u8).collect();
            let mut now = last.clone();
            let mut differ = Vec::new();
            for slot in 0..count {
                if random() % 9 == 0 {
                    now[slot * step + random() % step] ^= 1 + (random() % 255) as u8;
                    differ.push(1000 + slot as u32);
                }
            }
            let mut out = Vec::new();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert_eq!(out, differ);
            assert_eq!(last, now);
            out.clear();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert!(out.is_empty());
        }
    }
}
