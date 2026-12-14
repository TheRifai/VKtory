//! `VICTORY_RAIN_RANGE`: the height range of the rain map that belongs to another frame.
//!
//! **The bug.** For the rain the title draws a height map from above. Its update keeps the view for
//! that map and the height range of it in one object. For the draws it copies the view, not the
//! range. The build of the map reads the range later, from the object itself: when the next update
//! came first, one frame's heights are read with another frame's range. Other projects name this as the
//! cause of fog that jumps in rain. The code allows it; with our layer it has not been seen yet, which is
//! what `count` is for (docs/learnings/title-bug-fixes.md).
//!
//! **`count`** changes nothing the title reads. It saves the range in the very call that copies the
//! view and counts how often the build reads another one than was saved. **`fix`** gives the build
//! the saved range, and still counts.
//!
//! **When `fix` may be used:** after a `count` run in rain with ranges that differ, at least 1,000
//! copies that a later copy closed with their draws and then their build, and no split one. A split copy
//! (built before its draws, or only one of the two) would mean that the build reads a range
//! saved for another map. The last copy has no later one, so it is told apart and proves nothing:
//! a run is judged by the last line in which it is both drawn and built, or neither, and the very last
//! line must say 0 split too.
//!
//! Adapted from larp `rainrange.rs` (gamingwithhomie) and Mandy's `title_fixes.rs` (e620718e4), both
//! GPL-3.0; the counting by copy is our own.

use super::{Title, put_in, redirect, report::Counts, word};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use victory_sites::RainRange;

/// Owner: the maintainer's yes of 2026-12-14 for this one fix in the title's code. Reason: fog that
/// may jump in rain. Removal: when a `count` run in rain shows no range that differs.
fn wanted() -> &'static str {
    word("VICTORY_RAIN_RANGE", std::env::var("VICTORY_RAIN_RANGE").ok().as_deref(), &["0", "count", "fix"])
}

static TITLE: Title<RainRange> = Title::unset();
static FIX: AtomicBool = AtomicBool::new(false);

/// The copies of the view, numbered from 1.
struct Copies {
    /// The newest copy: its number times 8, plus [`DRAWN`], [`BUILT`] and [`EARLY`].
    newest: AtomicU64,
    /// The range saved with each of the last copies, by number (both `f32` in one).
    ranges: [AtomicU64; 4],
    /// Copies a later one closed: drawn and then built, neither, anything else.
    whole: AtomicU64,
    unused: AtomicU64,
    split: AtomicU64,
    /// Builds that read a range after the first copy, and how many of them found another one than
    /// was saved.
    builds: AtomicU64,
    differ: AtomicU64,
}
const DRAWN: u64 = 1;
const BUILT: u64 = 2;
/// Built before it was drawn: the build was about another copy's map.
const EARLY: u64 = 4;
const WHOLE: u64 = DRAWN | BUILT;

static COPIES: Copies = Copies {
    newest: AtomicU64::new(0),
    ranges: [const { AtomicU64::new(0) }; 4],
    whole: AtomicU64::new(0),
    unused: AtomicU64::new(0),
    split: AtomicU64::new(0),
    builds: AtomicU64::new(0),
    differ: AtomicU64::new(0),
};

thread_local! {
    /// The range this thread's build reads: both of its reads come from here.
    static BUILD_RANGE: Cell<u64> = const { Cell::new(0) };
    /// Whether the build that runs on this thread has one (no copy was made yet: it has none).
    static HAS_RANGE: Cell<bool> = const { Cell::new(false) };
}

fn counts() -> Option<String> {
    let newest = COPIES.newest.load(Relaxed);
    let [whole, unused, split, builds, differ] =
        [&COPIES.whole, &COPIES.unused, &COPIES.split, &COPIES.builds, &COPIES.differ].map(|c| c.load(Relaxed));
    let drawn = if newest & DRAWN != 0 { "yes" } else { "no" };
    let built = match newest & (BUILT | EARLY) {
        0 => "no",
        BUILT => "yes",
        _ => "too early",
    };
    (newest > 0).then(|| {
        format!(
            "rain range: {differ} of {builds} builds met another range than their copy's; of {} copies {whole} were drawn and built, {unused} neither, {split} split; the last one (counted nowhere): drawn {drawn}, built {built}",
            newest / 8
        )
    })
}

/// Puts in what the switch asks for and says so in the log: what to report, if anything.
///
/// # Safety
/// `base` is the mapped title executable that `sites` belong to; no title code is running.
pub(super) unsafe fn start(base: usize, sites: Option<&'static RainRange>) -> Option<Counts> {
    let mode = wanted();
    // SAFETY: from the contract.
    let install = |sites| unsafe { install(base, sites, mode == "fix") };
    put_in("rain range fix", "VICTORY_RAIN_RANGE", mode, sites, install).then_some(counts)
}

/// # Safety
/// `base` is the mapped image `sites` belong to; none of its code is running.
unsafe fn install(base: usize, sites: &'static RainRange, fix: bool) -> Result<(), &'static str> {
    TITLE.set(base, sites);
    FIX.store(fix, Relaxed);
    let calls = [
        (&sites.copy_view, copy_view as *const () as usize),
        (&sites.draw_view, draw_view as *const () as usize),
        (&sites.build_low, build_low as *const () as usize),
        (&sites.build_high, build_high as *const () as usize),
    ];
    // SAFETY: from the contract; each function below has its call's type.
    unsafe { redirect(base, &calls) }
}

/// Both ends of the range at `at`, in one read.
///
/// # Safety
/// `at` is the range in the title's rain object.
unsafe fn range_at(at: usize) -> u64 {
    let range: u64;
    // SAFETY: from the contract. One load, which the processor allows at any address. The title's update
    // may write the two ends meanwhile, one after the other; its own build takes no lock either.
    unsafe { std::arch::asm!("mov {}, qword ptr [{}]", out(reg) range, in(reg) at, options(nostack, readonly, preserves_flags)) };
    range
}

/// In place of the copy of the view: the copy, then the range that goes with it.
extern "system" fn copy_view(to: *mut u8, from: *const u8, len: usize) -> *mut u8 {
    let (base, sites) = TITLE.get();
    // SAFETY: the function this call went to, with its own arguments. The copy's place is at a fixed
    // distance from the range, in one object.
    let range = unsafe {
        let copy: extern "system" fn(*mut u8, *const u8, usize) -> *mut u8 = std::mem::transmute(base + sites.copy_view.target);
        copy(to, from, len);
        range_at(to as usize + sites.range - sites.view)
    };
    let number = COPIES.newest.load(SeqCst) / 8 + 1;
    COPIES.ranges[(number % 4) as usize].store(range, SeqCst);
    let closed = COPIES.newest.swap(number * 8, SeqCst);
    if closed >= 8 {
        let into = match closed % 8 {
            0 => &COPIES.unused,
            WHOLE => &COPIES.whole,
            _ => &COPIES.split,
        };
        into.fetch_add(1, Relaxed);
    }
    to
}

/// In place of "use the copied view for the draws".
extern "system" fn draw_view(view: *const u8) {
    let (base, sites) = TITLE.get();
    if COPIES.newest.load(SeqCst) != 0 {
        COPIES.newest.fetch_or(DRAWN, SeqCst);
    }
    // SAFETY: the function this call went to, with its own argument.
    unsafe {
        let use_view: extern "system" fn(*const u8) = std::mem::transmute(base + sites.draw_view.target);
        use_view(view);
    }
}

/// The title's rain object, as the two calls in the build ask for it.
fn rain_object() -> usize {
    let (base, sites) = TITLE.get();
    // SAFETY: the function both calls went to; it takes nothing.
    unsafe {
        let object: extern "system" fn() -> usize = std::mem::transmute(base + sites.build_low.target);
        object()
    }
}

/// In place of "the rain object" for the range's low end, the build's first read: the title reads
/// that end at a fixed distance from what this returns, and nothing else of it.
extern "system" fn build_low() -> usize {
    let (_, sites) = TITLE.get();
    let object = rain_object();
    if object == 0 || COPIES.newest.load(SeqCst) == 0 {
        HAS_RANGE.set(false);
        return object;
    }
    let built = |newest| Some(newest | BUILT | if newest & DRAWN == 0 { EARLY } else { 0 });
    let (Ok(newest) | Err(newest)) = COPIES.newest.fetch_update(SeqCst, SeqCst, built);
    let number = newest / 8;
    let saved = COPIES.ranges[(number % 4) as usize].load(SeqCst);
    COPIES.builds.fetch_add(1, Relaxed);
    // SAFETY: the range in the title's object.
    if unsafe { range_at(object + sites.range) } != saved {
        COPIES.differ.fetch_add(1, Relaxed);
    }
    BUILD_RANGE.set(saved);
    HAS_RANGE.set(true);
    range_for_the_build(object, sites)
}

/// In place of "the rain object" for the range's high end, right after [`build_low`] on the same
/// thread.
extern "system" fn build_high() -> usize {
    let (_, sites) = TITLE.get();
    range_for_the_build(rain_object(), sites)
}

/// `object`, or with the fix an address whose range is the one saved for this build.
fn range_for_the_build(object: usize, sites: &RainRange) -> usize {
    if FIX.load(Relaxed) && HAS_RANGE.get() {
        BUILD_RANGE.with(|r| (r.as_ptr() as usize).wrapping_sub(sites.range))
    } else {
        object
    }
}

#[cfg(test)]
#[path = "rain_tests.rs"]
mod tests;
