//! The frame blocks, on a made-up image: our own stand-ins for the title's functions, reached through
//! the calls that are counted.

use super::*;
use crate::title_fixes::testimage::{TestImage, goes_to, off_writes_nothing, refuses_every_changed_byte, with_stock_bytes};
use std::sync::Mutex;

/// The counts are one for the process: one test at a time uses them.
static ONE: Mutex<()> = Mutex::new(());

fn sites() -> &'static FrameBlocks {
    victory_sites::BUILDS[0].frame_blocks.as_ref().unwrap()
}

fn stock() -> Vec<(usize, &'static [u8])> {
    sites().calls().map(|c| (c.rva, &c.bytes[..])).collect()
}

extern "system" fn slow() -> usize {
    std::thread::sleep(Duration::from_millis(20));
    0x77
}

/// The title's functions: a take returns rcx + rdx + r8, a share wait takes 20 ms, the marks return
/// their argument.
fn image() -> TestImage {
    const SUM: &[u8] = &[0x48, 0x8d, 0x04, 0x11, 0x4c, 0x01, 0xc0, 0xc3]; // lea rax, [rcx+rdx]; add rax, r8; ret
    const SAME: &[u8] = &[0x48, 0x89, 0xc8, 0xc3]; // mov rax, rcx; ret
    let s = sites();
    let mut wait = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [slow]
    wait.extend((slow as *const () as u64).to_le_bytes());
    let [a, b] = &s.takers;
    let mut parts: Vec<(usize, &[u8])> = stock();
    parts.extend([(a.take.target, SUM), (b.take.target, SUM), (a.wait_begins.target, SAME), (a.after_sleep.target, SAME)]);
    parts.push((a.share[0].target, &wait));
    let image = with_stock_bytes(&parts);
    image.memory(s.made, 4);
    image.write(s.made, &32u32.to_le_bytes());
    // SAFETY: `image` has this build's calls, and nothing runs in it.
    unsafe { install(image.base(), s) }.unwrap();
    image
}

#[test]
fn takes_and_both_waits_are_counted_and_passed_on() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let image = image();
    // SAFETY: the calls' targets: our functions, which call the stand-ins.
    let call = |rva, a: usize, b: usize, c: usize| unsafe {
        let f: extern "system" fn(usize, usize, usize) -> usize = std::mem::transmute(goes_to(image.base(), rva));
        f(a, b, c)
    };
    let before = [TAKEN.load(Relaxed), SHARE.count.load(Relaxed), FREE.count.load(Relaxed)];
    let (share_ns, free_ns) = (SHARE.ns.load(Relaxed), FREE.ns.load(Relaxed));
    for taker in &sites().takers {
        assert_eq!(call(taker.take.rva, 1, 20, 300), 321);
        for share in &taker.share {
            assert_eq!(call(share.rva, 0, 1, 1), 0x77);
        }
        assert_eq!(call(taker.wait_begins.rva, 5, 0, 0), 5);
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(10));
            assert_eq!(call(taker.after_sleep.rva, 6, 0, 0), 6);
        }
    }
    let after = [TAKEN.load(Relaxed), SHARE.count.load(Relaxed), FREE.count.load(Relaxed)];
    assert_eq!(after, [before[0] + 2, before[1] + 4, before[2] + 2]);
    let ms = 1_000_000;
    let share = SHARE.ns.load(Relaxed) - share_ns;
    assert!((76 * ms..2000 * ms).contains(&share), "four waits of 20 ms: {share} ns");
    let free = FREE.ns.load(Relaxed) - free_ns;
    assert!((56 * ms..2000 * ms).contains(&free), "twice three times 10 ms: {free} ns");
    let longest = FREE.longest_ns.load(Relaxed);
    assert!((28 * ms..1000 * ms).contains(&longest), "one whole wait, not one step of it: {longest} ns");
    let words = counts().unwrap();
    assert!(words.contains("of 32 made"), "{words}");
}

#[test]
fn one_changed_byte_and_nothing_is_written() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: made-up images with this build's calls.
    off_writes_nothing(&stock(), |base| unsafe { start(base, Some(sites())) });
    // SAFETY: as above.
    refuses_every_changed_byte(&stock(), |base| unsafe { install(base, sites()) });
}

/// The waits and marks of both functions are called through the first one's targets.
#[test]
fn both_functions_wait_the_same_way() {
    let [a, b] = &sites().takers;
    assert!([a.share[1], b.share[0], b.share[1]].iter().all(|c| c.target == a.share[0].target));
    assert_eq!(a.wait_begins.target, b.wait_begins.target);
    assert_eq!(a.after_sleep.target, b.after_sleep.target);
}
