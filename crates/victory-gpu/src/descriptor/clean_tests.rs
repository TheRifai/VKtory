//! Tests of what tells placed views apart: the words a view's kind uses, and none of the junk the
//! title leaves between and after them (`super::clean`).

use super::*;

/// The view dimensions and how many union words a view of each uses, written out here on its own:
/// the production table (`clean::used_words`) comes from struct layouts, this one from the D3D12
/// documentation's member lists. The multisampled views' one field has no meaning
/// (`UnusedField_NothingToDefine`), so it counts as none.
const SRV_USED: [(u32, usize); 11] = [
    (1, 5),
    (2, 3),
    (3, 5),
    (4, 4),
    (5, 6),
    (6, 0),
    (7, 2),
    (8, 3),
    (9, 3),
    (10, 5),
    (11, 2),
];
const UAV_USED: [(u32, usize); 8] = [
    (1, 7),
    (2, 1),
    (3, 3),
    (4, 2),
    (5, 4),
    (6, 0),
    (7, 2),
    (8, 3),
];
/// No view dimension: such a view keeps its whole union.
const NO_DIMENSION: u32 = 0x40;

/// A kind of placed view.
struct Kind {
    unordered: bool,
    dimension: u32,
    /// The dimension of the resource it describes.
    of: u32,
    /// Which of its 16 words are its own (the rest is junk).
    own: [bool; 16],
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let view = if self.unordered { "UAV" } else { "SRV" };
        write!(f, "{view} {} of a resource {}", self.dimension, self.of)
    }
}

/// Every kind of placed view, and the views of buffers that say they are something else: those are
/// read as buffer views (`range::buffer_range`, vkback), so they keep their whole union.
fn kinds() -> Vec<Kind> {
    const BUFFER: u32 = 1;
    const TEXTURE_2D: u32 = 3;
    let kind = |unordered: bool, dimension: u32, of: u32, used: usize| {
        let union = if unordered { 2 } else { 4 };
        let own = std::array::from_fn(|k| {
            k < union && (unordered || k != 3)
                || (union..union + used).contains(&k)
                || k == 10
                || k == 11
        });
        Kind {
            unordered,
            dimension,
            of,
            own,
        }
    };
    let mut all = Vec::new();
    for (unordered, table, whole) in [(false, &SRV_USED[..], 6), (true, &UAV_USED[..], 8)] {
        for &(dimension, used) in table {
            let of = if dimension == BUFFER {
                BUFFER
            } else {
                TEXTURE_2D
            };
            all.push(kind(unordered, dimension, of, used));
            if dimension != BUFFER {
                all.push(kind(unordered, dimension, BUFFER, whole));
            }
        }
        all.push(kind(unordered, NO_DIMENSION, TEXTURE_2D, whole));
    }
    all
}

/// A resource description of dimension `of` that no other test uses (the table is one for all).
fn resource_of(test: u32, kind: usize, of: u32) -> [u32; 14] {
    let mut words =
        std::array::from_fn(|k| 0x5ee0_0000 | test << 16 | (kind as u32) << 8 | k as u32);
    words[0] = of;
    words
}

/// A word that differs for every `n`.
fn junk(n: u32, word: usize) -> u32 {
    n.wrapping_add(1)
        .wrapping_mul(0x9e37_79b1)
        .rotate_left(word as u32)
}

fn place(unordered: bool, resource: &[u32; 14], desc: &[u32; 16], at: u64) {
    if unordered {
        create_placed_uav(std::ptr::null(), resource, desc, at);
    } else {
        create_placed_srv(std::ptr::null(), resource, desc, at);
    }
}

/// How many shapes and how many entries the table holds of views of `resource`, its filler aside.
fn held(resource: &[u32; 14]) -> (usize, usize) {
    let views = views_read();
    let same = |r: &[u32; 14]| r[2..13] == resource[2..13] && r[0] == resource[0];
    (
        views.shapes.iter().filter(|s| same(&s.1)).count(),
        views
            .list
            .iter()
            .filter(|(v, _)| matches!(v, View::Placed(_, r, _) if same(r)))
            .count(),
    )
}

/// The leak of the standing city (1,858,112 shapes in 30 minutes): one view written again and again
/// with whatever the title's stack held in the words no field covers. It is one shape, and past
/// 1 TiB, where a record cannot hold the address, one entry.
#[test]
fn junk_between_a_views_fields_makes_no_new_views() {
    const VIEWS: u32 = 20_000;
    let slots = [0u64; 4];
    let at = slots.as_ptr() as u64;
    let mut found = Vec::new();
    for (i, kind) in kinds().into_iter().enumerate() {
        let Kind {
            unordered,
            dimension,
            of,
            own,
        } = kind;
        let mut resource = resource_of(1, i, of);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
        desc[1] = dimension;
        for n in 0..VIEWS {
            for k in (0..16).filter(|&k| !own[k]) {
                desc[k] = junk(n, k);
            }
            (resource[1], resource[13]) = (junk(n, 1), junk(n, 13));
            let placed = 0xd_4940_0000 + u64::from(n) * 0x1_0000;
            (desc[10], desc[11]) = (placed as u32, (placed >> 32) as u32);
            place(unordered, &resource, &desc, at);
            (desc[10], desc[11]) = (0, 0x100);
            place(unordered, &resource, &desc, at);
        }
        let (shapes, entries) = held(&resource);
        found.push((kind.to_string(), shapes, entries));
    }
    let wrong: Vec<_> = found
        .iter()
        .filter(|&&(_, shapes, entries)| (shapes, entries) != (1, 1))
        .collect();
    assert!(
        wrong.is_empty(),
        "(view, shapes, entries) of {VIEWS} views each, want 1 and 1: {wrong:?}"
    );
}

/// The other half: no two views that differ in a word of their own are one.
#[test]
fn every_word_of_a_view_tells_it_apart() {
    let slots = [0u64; 4];
    let at = slots.as_ptr() as u64;
    let words = || unsafe { *(at as *const [u32; 3]) };
    for (i, kind) in kinds().into_iter().enumerate() {
        let Kind {
            unordered,
            dimension,
            of,
            own,
        } = kind;
        let resource = resource_of(2, i, of);
        // Past 1 TiB too: a table entry.
        for high in [0xd, 0x100] {
            let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
            (desc[1], desc[10], desc[11]) = (dimension, 0x4940_0000, high);
            place(unordered, &resource, &desc, at);
            let first = words();
            let mut seen = std::collections::BTreeSet::from([first]);
            // (Another dimension is another kind: the table test below.)
            for k in (0..16).filter(|&k| own[k] && k != 1) {
                let mut other = desc;
                other[k] ^= 1;
                place(unordered, &resource, &other, at);
                assert!(seen.insert(words()), "{kind} word {k}");
            }
            for k in (0..14).filter(|k| ![1, 13].contains(k)) {
                let mut other = resource;
                other[k] ^= 0x100_0000;
                place(unordered, &other, &desc, at);
                assert!(seen.insert(words()), "{kind} resource word {k}");
            }
            for k in (0..16).filter(|&k| !own[k]) {
                let mut other = desc;
                other[k] ^= 1;
                place(unordered, &resource, &other, at);
                assert_eq!(words(), first, "{kind} junk word {k}");
            }
        }
    }
}

/// A view read back from its record is the title's, its address included, with zeros for the junk.
#[test]
fn a_record_gives_back_the_view_without_its_junk() {
    let slots = [0u64; 4];
    let at = slots.as_ptr() as u64;
    for (i, kind) in kinds().into_iter().enumerate() {
        let Kind {
            unordered,
            dimension,
            of,
            own,
        } = kind;
        let resource = resource_of(3, i, of);
        let mut bare = resource;
        (bare[1], bare[13]) = (0, 0);
        for high in [0xd, 0x100] {
            let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
            (desc[1], desc[10], desc[11]) = (dimension, 0x4940_0000, high);
            place(unordered, &resource, &desc, at);
            let want = std::array::from_fn(|k| if own[k] { desc[k] } else { 0 });
            assert_eq!(
                view(at),
                Some(View::Placed(unordered, bare, want)),
                "{kind}"
            );
        }
    }
}

/// `VICTORY_VIEW_CLEAN=0`: the view as the title wrote it, so its record too.
#[test]
fn switched_off_every_word_stays() {
    for (
        i,
        Kind {
            unordered,
            dimension,
            of,
            ..
        },
    ) in kinds().into_iter().enumerate()
    {
        let resource = resource_of(4, i, of);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
        desc[1] = dimension;
        assert_eq!(
            placed_view(unordered, resource, desc, false),
            View::Placed(unordered, resource, desc)
        );
        assert_ne!(
            placed_view(unordered, resource, desc, true),
            View::Placed(unordered, resource, desc)
        );
    }
}

/// Words as the title wrote them (run T-leakkeys, the first placed view of the city; the log leaves
/// the address out, so words 10 and 11 are ours): a raw buffer view, 0xffff after its last field and
/// at the end of its resource's description.
#[test]
fn the_titles_junk_goes_and_its_fields_stay() {
    let resource = [
        1, 0, 0, 0, 0xae0_0000, 0, 1, 0x1_0001, 0, 1, 0, 1, 0, 0xffff,
    ];
    let desc = [
        0x27,
        1,
        0x1688,
        0,
        0,
        0,
        0x2b8_0000,
        0,
        1,
        0xffff,
        0x4940_0000,
        0xd,
        0,
        0,
        0,
        0,
    ];
    let (mut bare, mut want) = (resource, desc);
    (bare[13], want[9]) = (0, 0);
    assert_eq!(
        placed_view(false, resource, desc, true),
        View::Placed(false, bare, want)
    );
}
