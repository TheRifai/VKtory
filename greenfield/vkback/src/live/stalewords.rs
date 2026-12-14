//! The slots nulled because their placed texture was superseded, and the words each held then.
//!
//! Such a slot is left null while the index slots bring the same words, and written again when a list reads them (a
//! draw's table), as victory-gpu makes such a record's texture only at its first use
//! (`VulkanBackend::supersede_placed`). Other words end the memory, and so do the zeros of a title that emptied the
//! slot: the same words after that are a new write (issue #128).

use crate::fx::FxMap;
use crate::slotcache::SlotCache;
use frame::scan::SlotRead;

/// Who brings a slot's words.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Bringer {
    /// The heap sync, with an Execute: what the title wrote, in order.
    Execute,
    /// The slots written again at an Execute (`Live::retry_slot_reads`): title memory as it is at this replay, ahead
    /// of what Executes still to come bring.
    Retry,
    /// A list's table read: title memory as it was when the list was recorded, behind its Execute.
    List,
}

/// What a read of a slot asks for.
#[derive(Debug, PartialEq)]
pub(super) enum Read {
    /// The cache holds these words: nothing to write.
    Cached,
    /// The words the slot was nulled with, at the index slots: it stays null until a list reads it.
    LeftNull,
    /// The slot is to be written. `again`: with the words it was nulled with.
    Write { again: bool },
}

/// The nulled slots by address (see the module): at most one entry per slot, and none for a slot the cache has words of.
#[derive(Default)]
pub(super) struct StaleWords(FxMap<u64, [u32; 3]>);

impl StaleWords {
    /// The slot at `addr` was nulled by a supersede: its words go from the cache to here.
    pub(super) fn nulled(&mut self, cache: &mut SlotCache, addr: u64) {
        let words = cache.get(addr);
        if words != [0; 3] {
            self.0.insert(addr, words);
            cache.remove(addr);
        }
    }

    /// `by` brings the words of slot `r`. `primary`: its index in the cache's primary table, where it has one.
    #[inline]
    pub(super) fn read(&mut self, cache: &mut SlotCache, r: &SlotRead, primary: Option<u32>, by: Bringer) -> Read {
        let cached = match primary {
            Some(index) => Some(cache.primary(index)),
            None => cache.other_slot_mut(r.addr).copied(),
        };
        let hit = cached == Some(r.words);
        // A nulled slot has no words in the cache, which reads as zeros, with or without an entry. Only an Execute's
        // zeros say that the title emptied it since: a list's can be from before the words, a retry's from after them.
        if hit || (cached.is_none() && r.words == [0; 3]) {
            if by == Bringer::Execute && r.words == [0; 3] && !self.0.is_empty() {
                self.0.remove(&r.addr);
            }
            return if hit { Read::Cached } else { Read::Write { again: false } };
        }
        if self.0.is_empty() {
            return Read::Write { again: false };
        }
        if by != Bringer::List && self.0.get(&r.addr) == Some(&r.words) {
            return Read::LeftNull;
        }
        Read::Write { again: self.0.remove(&r.addr) == Some(r.words) }
    }
}

#[cfg(test)]
mod tests {
    use super::Bringer::*;
    use super::*;

    const HEAP: u64 = 0x10000;
    const OLD: [u32; 3] = [7, 8, 9];
    const OTHER: [u32; 3] = [4, 5, 6];
    const ZEROS: [u32; 3] = [0; 3];

    /// A slot that showed `OLD` and was nulled by a supersede.
    struct Slot {
        cache: SlotCache,
        stale: StaleWords,
        addr: u64,
        primary: Option<u32>,
    }

    impl Slot {
        fn nulled(addr: u64, primary: Option<u32>) -> Self {
            let mut s = Slot { cache: Default::default(), stale: Default::default(), addr, primary };
            s.cache.set_primary(HEAP, HEAP + 32 * 16, Some(1));
            s.shows(OLD);
            s.stale.nulled(&mut s.cache, addr);
            s
        }

        /// The cache has `words` for it.
        fn shows(&mut self, words: [u32; 3]) {
            match self.primary {
                Some(index) => self.cache.store_primary(index, words, false),
                None => self.cache.insert_other(self.addr, words),
            }
        }

        fn read(&mut self, by: Bringer, words: [u32; 3]) -> Read {
            self.stale.read(&mut self.cache, &SlotRead { addr: self.addr, words }, self.primary, by)
        }
    }

    /// The three places a slot's words are kept: the primary table, a page, an entry of its own (gone once nulled).
    fn each(check: impl Fn(Slot)) {
        for (addr, primary) in [(HEAP + 32 * 3, Some(3)), (0x40020, None), (0x40008, None)] {
            check(Slot::nulled(addr, primary));
        }
    }

    const WRITE: Read = Read::Write { again: false };

    #[test]
    fn the_old_words_leave_it_null_until_a_list_reads_them() {
        each(|mut s| {
            assert_eq!(s.read(Execute, OLD), Read::LeftNull);
            assert_eq!(s.read(Retry, OLD), Read::LeftNull);
            assert_eq!(s.read(List, OLD), Read::Write { again: true });
            assert_eq!(s.read(Execute, OLD), WRITE, "forgotten once written");
        });
    }

    #[test]
    fn emptied_by_the_title_the_old_words_are_a_new_write() {
        each(|mut s| {
            assert_ne!(s.read(Execute, ZEROS), Read::LeftNull);
            assert_eq!(s.read(Execute, OLD), WRITE);
        });
    }

    #[test]
    fn other_words_end_it() {
        for by in [Execute, Retry, List] {
            each(|mut s| {
                assert_eq!(s.read(by, OTHER), WRITE);
                assert_eq!(s.read(Execute, OLD), WRITE);
            });
        }
    }

    #[test]
    fn the_zeros_of_a_list_or_a_retry_do_not_end_it() {
        for by in [List, Retry] {
            each(|mut s| {
                assert_ne!(s.read(by, ZEROS), Read::LeftNull);
                assert_eq!(s.read(Execute, OLD), Read::LeftNull, "{by:?}");
            });
        }
    }

    #[test]
    fn another_slots_zeros_do_not_end_it() {
        each(|mut s| {
            let addr = std::mem::replace(&mut s.addr, 0x50020);
            let primary = s.primary.take();
            assert_eq!(s.read(Execute, ZEROS), WRITE, "no entry: written once, as null");
            (s.addr, s.primary) = (addr, primary);
            assert_eq!(s.read(Execute, OLD), Read::LeftNull);
        });
    }

    #[test]
    fn words_in_the_cache_are_a_hit_for_anyone() {
        each(|mut s| {
            s.shows(OTHER);
            for by in [Execute, Retry, List] {
                assert_eq!(s.read(by, OTHER), Read::Cached);
            }
        });
    }

    #[test]
    fn a_slot_with_no_words_is_not_remembered() {
        let mut s = Slot::nulled(0x40020, None);
        s.addr = 0x40040;
        s.stale.nulled(&mut s.cache, 0x40040);
        assert_eq!(s.read(Execute, OLD), WRITE);
    }
}
