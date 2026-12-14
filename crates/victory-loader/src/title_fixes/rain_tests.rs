//! The rain range, on a made-up image: our own stand-ins for the title's copy, its view call and its
//! rain object, reached through the calls the fix redirects. One test uses the title's own calls and
//! its own way to its rain object, when the executable is there (`realtitle`).

use super::*;
use crate::title_fixes::realtitle;
use crate::title_fixes::testimage::{TestImage, goes_to, off_writes_nothing, refuses_every_changed_byte, with_stock_bytes};
use std::sync::{Mutex, MutexGuard};

/// Where the fix finds the title and its counts are one for the process: one test at a time.
static ONE: Mutex<()> = Mutex::new(());

fn sites() -> &'static RainRange {
    victory_sites::BUILDS[0].rain_range.as_ref().unwrap()
}

/// `memcpy(rcx, rdx, r8)`: push rdi, rsi; rep movsb; pop; returns rcx.
const COPY: &[u8] = &[
    0x57, 0x56, 0x48, 0x89, 0xc8, 0x48, 0x89, 0xcf, 0x48, 0x89, 0xd6, 0x4c, 0x89, 0xc1, 0xf3, 0xa4, 0x5e, 0x5f, 0xc3,
];

/// Waits for the other tests here and puts the counts back at 0.
fn one() -> MutexGuard<'static, ()> {
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    for c in [&COPIES.newest, &COPIES.whole, &COPIES.unused, &COPIES.split, &COPIES.builds, &COPIES.differ] {
        c.store(0, Relaxed);
    }
    one
}

/// The title's rain object and the calls around it.
struct Rain {
    base: usize,
    _image: Option<TestImage>,
    object: Box<[u64; 0x400]>,
    _one: MutexGuard<'static, ()>,
}

impl Rain {
    fn with(fix: bool) -> Self {
        let _one = one();
        let s = sites();
        let object = Box::new([0u64; 0x400]);
        let mut get = vec![0x48, 0xb8]; // mov rax, object; ret
        get.extend((object.as_ptr() as u64).to_le_bytes());
        get.push(0xc3);
        let mut parts: Vec<(usize, &[u8])> = s.calls().map(|c| (c.rva, &c.bytes[..])).to_vec();
        parts.extend([(s.copy_view.target, COPY), (s.draw_view.target, &[0xc3]), (s.build_low.target, &get)]);
        let image = with_stock_bytes(&parts);
        // SAFETY: `image` has this build's calls, and nothing runs in it.
        unsafe { install(image.base(), s, fix) }.unwrap();
        Self { base: image.base(), _image: Some(image), object, _one }
    }

    /// The same in the mapped title, with the fix: its own calls and its own way to the object. Its
    /// `memcpy` is an import that nothing fills in here, so that one is ours.
    fn in_the_title() -> Option<Self> {
        /// The title's pointer to its rain object, and its import slot for `memcpy`.
        const OBJECT: usize = 0x8527bc0;
        const MEMCPY: usize = 0x6794358;
        extern "system" fn memcpy(to: *mut u8, from: *const u8, len: usize) -> *mut u8 {
            // SAFETY: `copy` below passes two places of `len` bytes inside its object.
            unsafe { std::ptr::copy(from, to, len) };
            to
        }
        let t = realtitle::get()?;
        let _one = one();
        let object = Box::new([0u64; 0x400]);
        t.write(OBJECT, object.as_ptr());
        // What the build does with the two answers: movss xmm0, [rax + the range's low, then high end].
        let s = sites();
        assert_eq!([&s.build_low, &s.build_high].map(|c| t.read::<u32>(c.rva + 9) as usize), [s.range, s.range + 4]);
        // SAFETY: the mapped executable of this build; none of its code runs now, and no other test
        // calls its `memcpy`.
        assert!(unsafe { crate::hooks::write_code(t.base + MEMCPY, &(memcpy as *const () as usize).to_le_bytes()) });
        // SAFETY: as above.
        unsafe { install(t.base, t.build.rain_range.as_ref().unwrap(), true) }.unwrap();
        Some(Self { base: t.base, _image: None, object, _one })
    }

    /// What the title's update does: a new view and a new range.
    fn update(&mut self, view: u64, range: (f32, f32)) {
        self.object[4] = view; // the view is at +0x20
        self.object[sites().range / 8] = (range.1.to_bits() as u64) << 32 | range.0.to_bits() as u64;
    }

    fn copy(&mut self) {
        // SAFETY: the call's target: `copy_view`, or `COPY`; it copies inside the object.
        unsafe {
            let copy: extern "system" fn(*mut u8, *const u8, usize) -> *mut u8 =
                std::mem::transmute(goes_to(self.base, sites().copy_view.rva));
            let object = self.object.as_mut_ptr().cast::<u8>();
            let to = object.add(sites().view);
            assert_eq!(copy(to, object.add(0x20), 0x730), to);
        }
        assert_eq!(self.object[sites().view / 8], self.object[4], "the view was not copied");
    }

    fn draw(&self) {
        // SAFETY: the call's target: `draw_view`, or a `ret`.
        let draw: extern "system" fn(usize) = unsafe { std::mem::transmute(goes_to(self.base, sites().draw_view.rva)) };
        draw(self.object.as_ptr() as usize + sites().view);
    }

    /// One end of the range as the build reads it: `[rax+0xf50]` or `[rax+0xf54]` after the call.
    fn end(&self, call: &victory_sites::Call, offset: usize) -> f32 {
        // SAFETY: the call's target; what it returns holds a range at that distance.
        unsafe {
            let object: extern "system" fn() -> usize = std::mem::transmute(goes_to(self.base, call.rva));
            (object().wrapping_add(sites().range + offset) as *const f32).read()
        }
    }

    fn build(&self) -> (f32, f32) {
        (self.end(&sites().build_low, 0), self.end(&sites().build_high, 4))
    }

    /// whole, unused, split, builds, differ
    fn counted(&self) -> [u64; 5] {
        [&COPIES.whole, &COPIES.unused, &COPIES.split, &COPIES.builds, &COPIES.differ].map(|c| c.load(Relaxed))
    }
}

#[test]
fn count_sees_a_range_that_moved_on_and_changes_nothing() {
    let mut r = Rain::with(false);
    r.update(1, (10.0, 20.0));
    r.copy();
    r.draw();
    assert_eq!(r.build(), (10.0, 20.0));
    assert_eq!(r.counted(), [0, 0, 0, 1, 0]);
    r.copy();
    r.draw();
    r.update(2, (11.0, 21.0));
    assert_eq!(r.build(), (11.0, 21.0), "count must not change what the build reads");
    assert_eq!(r.counted(), [1, 0, 0, 2, 1]);
}

#[test]
fn fix_gives_the_build_the_range_of_its_own_copy() {
    let mut r = Rain::with(true);
    r.update(1, (10.0, 20.0));
    assert_eq!(r.build(), (10.0, 20.0), "no copy yet: the title's own range");
    r.copy();
    r.draw();
    r.update(2, (11.0, 21.0));
    assert_eq!(r.build(), (10.0, 20.0));
    r.copy();
    assert_eq!(r.build(), (11.0, 21.0));
}

/// A new update and copy between the build's two reads: both ends still belong together.
#[test]
fn a_copy_between_the_two_reads_mixes_nothing() {
    let mut r = Rain::with(true);
    r.update(1, (10.0, 20.0));
    r.copy();
    let low = r.end(&sites().build_low, 0);
    r.update(2, (11.0, 21.0));
    r.copy();
    assert_eq!((low, r.end(&sites().build_high, 4)), (10.0, 20.0));
}

/// In the mapped title: the build's range comes from the copy, also with a
/// copy between the two reads, and copies without their draws are counted as split.
#[test]
fn the_fix_works_at_the_titles_own_calls() {
    let Some(mut r) = Rain::in_the_title() else { return };
    r.update(1, (10.0, 20.0));
    assert_eq!(r.build(), (10.0, 20.0), "no copy yet");
    r.copy();
    r.update(2, (11.0, 21.0));
    assert_eq!(r.build(), (10.0, 20.0));
    let low = r.end(&sites().build_low, 0);
    r.copy();
    assert_eq!((low, r.end(&sites().build_high, 4)), (10.0, 20.0));
    assert_eq!(r.counted(), [0, 0, 1, 2, 2]);
    FIX.store(false, Relaxed);
    r.update(3, (12.0, 22.0));
    assert_eq!(r.build(), (12.0, 22.0), "count must not change what the build reads");
    assert_eq!(r.counted(), [0, 0, 1, 3, 3]);
}

#[test]
fn a_copy_is_judged_when_the_next_one_closes_it() {
    let mut r = Rain::with(false);
    r.copy();
    r.draw();
    assert_eq!(r.counted()[..3], [0, 0, 0], "the last copy is not judged");
    assert!(counts().unwrap().ends_with("the last one (counted nowhere): drawn yes, built no"), "{:?}", counts());
    r.copy(); // drawn, not built
    assert_eq!(r.counted()[..3], [0, 0, 1]);
    r.build();
    r.copy(); // built, not drawn
    assert_eq!(r.counted()[..3], [0, 0, 2]);
    r.copy(); // neither
    assert_eq!(r.counted()[..3], [0, 1, 2]);
    r.draw();
    r.build();
    r.copy(); // both
    assert_eq!(r.counted()[..3], [1, 1, 2]);
    r.build();
    r.draw();
    assert!(counts().unwrap().ends_with("drawn yes, built too early"), "{:?}", counts());
    r.copy(); // both, but the build came first: it read another copy's map
    assert_eq!(r.counted()[..3], [1, 1, 3]);
}

#[test]
fn one_changed_byte_and_nothing_is_written() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let stock = sites().calls().map(|c| (c.rva, &c.bytes[..]));
    // SAFETY: made-up images with this build's calls.
    off_writes_nothing(&stock, |base| unsafe { start(base, Some(sites())) });
    // SAFETY: as above.
    refuses_every_changed_byte(&stock, |base| unsafe { install(base, sites(), true) });
}

/// Both are called through the first one's target.
#[test]
fn both_reads_of_the_build_ask_one_function() {
    assert_eq!(sites().build_low.target, sites().build_high.target);
}
