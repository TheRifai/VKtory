//! Whether a repeated slot read may be left out within a list (`record::Open::slot`), asked for every slot a draw reads, on
//! all the title's recording threads at once: so it takes no lock and writes nothing the others read. Taking the view table's
//! lock here, for reading, was a sixth of those threads' time in a busy street (2026-12-04).

use super::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

/// Of each shape of placed views, which never change: 0 not asked yet, [`NEVER`], [`ALWAYS`], or [`FROM`] and the bytes from
/// the address to the view's start, modulo 4.
static SHAPES_ASKED: [AtomicU8; SHAPES] = [const { AtomicU8::new(0) }; SHAPES];
const NEVER: u8 = 1;
const ALWAYS: u8 = 2;
const FROM: u8 = 4;

/// Of each table entry: its generation, and in the two bits below 0 not asked yet, 1 no, 2 yes. In pieces, made when one
/// of theirs is asked about.
static ENTRIES_ASKED: [OnceLock<Box<[AtomicU32]>>; 256] = [const { OnceLock::new() }; 256];
const PIECE: usize = 1 << 14;

/// Whether a repeated read of these words may be left out. Not for words that name no view (vkback nulls such slots), nor
/// for views of textures that can be depth targets (vkback's depth twins act at every read of those), nor for views of memory
/// placed as a texture, nor for buffer views that do not start on 4 bytes (vkback copies their bytes at the first read in each
/// sync epoch, vkback `exact.rs`, so it must see every read; with the dedupe only the list's first op got a fresh copy).
pub(crate) fn slot_dedupable([tag, i, generation]: [u32; 3]) -> bool {
    if tag != VIEW_TAG {
        return false;
    }
    match generation >> KIND_SHIFT {
        // (The address' low bits are the word's: `constant_words`.)
        CONSTANT => i.is_multiple_of(4),
        PLACED => {
            let shape = (payload(i, generation) >> PLACED_ADDRESS_BITS) as usize;
            match SHAPES_ASKED[shape].load(Relaxed) {
                0 => ask_shape(shape, i),
                found => placed_repeats(found, i),
            }
        }
        0 => {
            let asked = ENTRIES_ASKED.get(i as usize / PIECE).and_then(|p| p.get()).map_or(0, |p| p[i as usize % PIECE].load(Relaxed));
            if asked >> 2 == generation && asked & 3 != 0 { asked & 3 == 2 } else { ask_entry(i, generation) }
        }
        _ => false,
    }
}

/// (`i`: a placed view's first word, its address' low bits are the word's: `placed_words`.)
fn placed_repeats(found: u8, i: u32) -> bool {
    match found {
        NEVER => false,
        ALWAYS => true,
        from => i.wrapping_add(u32::from(from - FROM)).is_multiple_of(4),
    }
}

#[cold]
fn ask_shape(shape: usize, i: u32) -> bool {
    let [first, second] = placed_words(shape as u32, 0);
    let Some(view) = views_read().placed_of(first, second) else {
        return false;
    };
    let found = match (&view, range::buffer_range(&view)) {
        (View::Placed(_, resource, _), _) if resource[0] != 1 => NEVER,
        (_, None) => ALWAYS,
        (_, Some((start, _))) => FROM + (start % 4) as u8,
    };
    SHAPES_ASKED[shape].store(found, Relaxed);
    placed_repeats(found, i)
}

#[cold]
fn ask_entry(i: u32, generation: u32) -> bool {
    // (Held until it is noted, so [`gone`] comes after it.)
    let views = views_read();
    let Some((view, _)) = views.list.get(i as usize).filter(|(_, current)| *current == generation) else {
        return false;
    };
    let aligned = || range::buffer_range(view).is_none_or(|(start, _)| start.is_multiple_of(4));
    let yes = match *view {
        View::Constant(address, _) => address.is_multiple_of(4),
        View::Sampler(_) | View::ConsoleSampler(_) => true,
        View::Shader(r, _) | View::Unordered(r, _, _) => !crate::resource::depth_capable(r as This) && aligned(),
        View::Placed(_, resource, _) => resource[0] == 1 && aligned(),
    };
    if let Some(piece) = ENTRIES_ASKED.get(i as usize / PIECE) {
        let piece = piece.get_or_init(|| (0..PIECE).map(|_| AtomicU32::new(0)).collect());
        piece[i as usize % PIECE].store(generation << 2 | (1 + u32::from(yes)), Relaxed);
    }
    yes
}

/// Entry `i` was freed with its resource (the table's lock is held alone).
pub(super) fn gone(i: u32) {
    if let Some(piece) = ENTRIES_ASKED.get(i as usize / PIECE).and_then(|p| p.get()) {
        piece[i as usize % PIECE].store(0, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(view: View) -> [u32; 3] {
        let [i, generation] = words_for(view);
        [VIEW_TAG, i, generation]
    }

    /// Asked twice: the second answer comes without the lock.
    fn repeats(w: [u32; 3]) -> bool {
        let first = slot_dedupable(w);
        assert_eq!(slot_dedupable(w), first);
        first
    }

    #[test]
    fn views_vkback_must_see_at_every_read_are_never_left_out() {
        assert!(!repeats([0, 0, 0]) && !repeats([VIEW_TAG, 0, 3 << KIND_SHIFT]), "no view");
        assert!(repeats(words(View::Constant(0x1_0000_0100, 256))));
        assert!(!repeats(words(View::Constant(0x1_0000_0102, 256))));
        // (A size no record holds: a table entry.)
        assert!(repeats(words(View::Constant(0x1_0000_0100, 1 << 23))));
        assert!(!repeats(words(View::Constant(0x1_0000_0102, 1 << 23))));
        assert!(repeats(words(View::Sampler([1; 13]))));
        // Placed memory: buffers of 4-byte elements from the fifth on, and of 2-byte ones from the third; a texture.
        let at = |resource: u32, format: u32, first: u32, address: u64| {
            let mut kind = [0u32; 14];
            (kind[0], kind[4], kind[6]) = (resource, 65536, 1);
            let desc = [format, 1, 0x1688, 0, first, 0, 64, 0, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
            words(View::Placed(false, kind, desc))
        };
        const R32_UINT: u32 = 42;
        const R16_UINT: u32 = 57;
        assert!(repeats(at(1, R32_UINT, 5, 0x2_0000_0000)));
        assert!(!repeats(at(1, R32_UINT, 5, 0x2_0000_0002)));
        assert!(!repeats(at(1, R16_UINT, 3, 0x2_0000_0000)));
        assert!(repeats(at(1, R16_UINT, 3, 0x2_0000_0002)));
        assert!(!repeats(at(3, R32_UINT, 0, 0x2_0000_0000)));
        // A shape nobody made yet.
        assert!(!repeats([VIEW_TAG, 0, PLACED << KIND_SHIFT | GENERATIONS]));
    }

    #[test]
    fn a_view_whose_resource_went_is_never_left_out() {
        let buffer = crate::resource::test_buffer(256);
        let of = |first: u32| View::Shader(buffer as usize, Some([57, 1, 0x1688, 0, first, 0, 16, 0, 0, 0]));
        let (even, odd) = (words(of(2)), words(of(1)));
        assert!(repeats(even) && !repeats(odd));
        forget(buffer as usize);
        assert!(!repeats(even) && !repeats(odd));
        // The next view of it has its entry at another generation.
        let again = words(of(2));
        assert!(again != even && repeats(again) && !repeats(even));
        slot_release(buffer);
    }

    fn slot_release(object: This) {
        crate::object::slot::<extern "system" fn(This) -> u32>(object, 0x10)(object);
    }
}
