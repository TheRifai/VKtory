//! `VICTORY_FRAME_BLOCKS=count`: do threads wait for the title's 32 blocks of view descriptors?
//!
//! Threads that record the title's command lists take room for descriptors in blocks of 256 KB. The
//! title makes 32 of them once, at the start; a thread waits when its share is used up, or when no
//! block is free (then in steps of one millisecond). **Whether any thread ever waits with our layer
//! is not known.** `count` counts the blocks taken and times both waits, in the two functions that
//! take a block. It changes nothing the title reads.
//!
//! **There is no switch for more blocks, on purpose.** Others make 96 (VIctory-xmem-bazzite, HioShan,
//! f70e028). The blocks are the last part of the title's view heap, which then has 1,769,472 slots.
//! vkback holds exactly the 1,245,184 of today (`layout.rs` `HEAP_SLOTS`) and refuses a bigger heap.
//! It has to hold more first, and that is only worth it if this count shows a wait.
//!
//! Not counted: the wait for the lock of the list of blocks, the work done just before a wait to get
//! blocks back, and a submission's wait for a free place in the queue. More blocks would not shorten
//! any of them.

use super::{Title, put_in, redirect, report::Counts, word};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use victory_sites::FrameBlocks;

/// Owner: the maintainer's yes of 2026-12-14 for this one count in the title's code. Reason: a
/// possible wait while a frame is recorded. Removal: when a `count` run in the city and the prison
/// shows no wait; else when the change it led to is decided.
fn wanted() -> &'static str {
    word("VICTORY_FRAME_BLOCKS", std::env::var("VICTORY_FRAME_BLOCKS").ok().as_deref(), &["0", "count"])
}

static TITLE: Title<FrameBlocks> = Title::unset();

/// One way to wait: how often, how long in all, the longest one.
struct Waits {
    count: AtomicU64,
    ns: AtomicU64,
    longest_ns: AtomicU64,
}

impl Waits {
    const fn none() -> Self {
        Self { count: AtomicU64::new(0), ns: AtomicU64::new(0), longest_ns: AtomicU64::new(0) }
    }

    /// Adds `more` to the total, for a wait that has taken `so_far`.
    fn add(&self, more: Duration, so_far: Duration) {
        self.ns.fetch_add(more.as_nanos() as u64, Relaxed);
        self.longest_ns.fetch_max(so_far.as_nanos() as u64, Relaxed);
    }

    fn words(&self) -> String {
        let ms = |ns: &AtomicU64| ns.load(Relaxed) as f64 / 1e6;
        format!("{} ({:.1} ms in all, longest {:.1} ms)", self.count.load(Relaxed), ms(&self.ns), ms(&self.longest_ns))
    }
}

static TAKEN: AtomicU64 = AtomicU64::new(0);
static SHARE: Waits = Waits::none();
static FREE: Waits = Waits::none();

thread_local! {
    /// When this thread's wait for a free block began, and up to when it is counted.
    static WAITING: Cell<Option<(Instant, Instant)>> = const { Cell::new(None) };
}

fn counts() -> Option<String> {
    let taken = TAKEN.load(Relaxed);
    let (base, sites) = TITLE.get();
    // SAFETY: the title's number of blocks made, 4 bytes.
    let made = unsafe { ((base + sites.made) as *const u32).read_volatile() };
    (taken > 0).then(|| {
        format!(
            "frame blocks: {taken} taken of {made} made; waits for a share {}; waits for a free block {}",
            SHARE.words(), FREE.words()
        )
    })
}

/// Puts in what the switch asks for and says so in the log: what to report, if anything.
///
/// # Safety
/// `base` is the mapped title executable that `sites` belong to; no title code is running.
pub(super) unsafe fn start(base: usize, sites: Option<&'static FrameBlocks>) -> Option<Counts> {
    let mode = wanted();
    // SAFETY: from the contract.
    let install = |sites| unsafe { install(base, sites) };
    put_in("frame blocks count", "VICTORY_FRAME_BLOCKS", mode, sites, install).then_some(counts)
}

/// # Safety
/// `base` is the mapped image `sites` belong to; none of its code is running.
unsafe fn install(base: usize, sites: &'static FrameBlocks) -> Result<(), &'static str> {
    TITLE.set(base, sites);
    let [a, b] = &sites.takers;
    let calls = [
        (&a.take, take_a as *const () as usize),
        (&b.take, take_b as *const () as usize),
        (&a.share[0], wait_for_share as *const () as usize),
        (&a.share[1], wait_for_share as *const () as usize),
        (&b.share[0], wait_for_share as *const () as usize),
        (&b.share[1], wait_for_share as *const () as usize),
        (&a.wait_begins, wait_begins as *const () as usize),
        (&b.wait_begins, wait_begins as *const () as usize),
        (&a.after_sleep, after_sleep as *const () as usize),
        (&b.after_sleep, after_sleep as *const () as usize),
    ];
    // SAFETY: from the contract; each function below has its call's type.
    unsafe { redirect(base, &calls) }
}

/// A block, or null when none is free.
type Take = extern "system" fn(usize, usize, usize) -> usize;

/// In place of the first try to take a block in the first function. Whoever tries gets one in the
/// end, so a first try is a block taken.
extern "system" fn take_a(list: usize, b: usize, c: usize) -> usize {
    take(0, list, b, c)
}

/// The same in the second function.
extern "system" fn take_b(list: usize, b: usize, c: usize) -> usize {
    take(1, list, b, c)
}

fn take(taker: usize, list: usize, b: usize, c: usize) -> usize {
    let (base, sites) = TITLE.get();
    TAKEN.fetch_add(1, Relaxed);
    // SAFETY: the function this call went to, with its own arguments.
    unsafe {
        let take: Take = std::mem::transmute(base + sites.takers[taker].take.target);
        take(list, b, c)
    }
}

/// In place of the wait for a share. The title's function returns at once when there is one by now; that
/// counts as a wait of about 0 ms, so the time says more than the count.
extern "system" fn wait_for_share(share: usize, b: u32, c: u32) -> usize {
    let (base, sites) = TITLE.get();
    let start = Instant::now();
    // SAFETY: the function this call went to, with its own arguments.
    let result = unsafe {
        let wait: extern "system" fn(usize, u32, u32) -> usize = std::mem::transmute(base + sites.takers[0].share[0].target);
        wait(share, b, c)
    };
    let waited = start.elapsed();
    SHARE.count.fetch_add(1, Relaxed);
    SHARE.add(waited, waited);
    result
}

/// In place of the title's own mark that a wait for a free block begins.
extern "system" fn wait_begins(mark: usize) -> usize {
    let (base, sites) = TITLE.get();
    let now = Instant::now();
    FREE.count.fetch_add(1, Relaxed);
    WAITING.set(Some((now, now)));
    // SAFETY: the function this call went to, with its own argument.
    unsafe {
        let begin: extern "system" fn(usize) -> usize = std::mem::transmute(base + sites.takers[0].wait_begins.target);
        begin(mark)
    }
}

/// In place of the title's own mark after each millisecond of that wait.
extern "system" fn after_sleep(mark: usize) -> usize {
    let (base, sites) = TITLE.get();
    if let Some((begin, counted)) = WAITING.get() {
        let now = Instant::now();
        FREE.add(now.saturating_duration_since(counted), now.saturating_duration_since(begin));
        WAITING.set(Some((begin, now)));
    }
    // SAFETY: the function this call went to, with its own argument.
    unsafe {
        let mark_time: extern "system" fn(usize) -> usize = std::mem::transmute(base + sites.takers[0].after_sleep.target);
        mark_time(mark)
    }
}

#[cfg(test)]
#[path = "frame_blocks_tests.rs"]
mod tests;
