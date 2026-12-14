//! Fixes for bugs in the title's own code, each behind its own switch and off by default (owner,
//! 2026-12-14: these fixes and no others; docs/TASKS.md "No game-specific code, patches or hacks").
//!
//! With a switch off nothing is written, no memory is taken and no thread is started. With it on,
//! a fix checks the build's hash and the stock bytes of **all** its places first, and then writes
//! all of them or none. It runs once, right after the executable is mapped, so no title thread can
//! be inside the code it changes.
//!
//! Nearly every place is a `call rel32`: it is pointed at a Rust function here, which does its part
//! and calls the title's own function ([`redirect`]). What the fixes counted is logged by one thread
//! of ours ([`report`]); no title thread logs.
//!
//! The places (offsets, stock bytes): `victory_sites`. What each bug is, how it was checked and
//! where the fix comes from: docs/learnings/title-bug-fixes.md.

use crate::hooks::{call_rel, write_code};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use victory_sites::{Call, Patch};

mod block;
mod report;
#[cfg(test)]
mod realtitle;
#[cfg(test)]
mod testimage;

// The fixes, one file each.

mod tint;

mod weather;

mod rain;

mod frame_blocks;

use block::Block;

/// Puts in the fixes whose switches ask for them, one log line each, and starts the thread that logs
/// their counts if there is any.
///
/// # Safety
/// `base` is the mapped title executable whose original BLAKE3 is `hash`, and no title code is
/// running yet.
pub(crate) unsafe fn start(base: usize, hash: &blake3::Hash) {
    let build = victory_sites::build(&hash.to_hex());
    let mut counts = Vec::new();

    // SAFETY: from this function's contract; the places are this build's.
    counts.extend(unsafe { tint::start(base, build.and_then(|b| b.tint_lookup.as_ref())) });

    // SAFETY: from this function's contract; the places are this build's.
    counts.extend(unsafe { weather::start(base, build.and_then(|b| b.weather.as_ref())) });

    // SAFETY: from this function's contract; the places are this build's.
    counts.extend(unsafe { rain::start(base, build.and_then(|b| b.rain_range.as_ref())) });

    // SAFETY: from this function's contract; the places are this build's.
    counts.extend(unsafe { frame_blocks::start(base, build.and_then(|b| b.frame_blocks.as_ref())) });

    report::every_ten_seconds(counts);
}

/// Puts a fix in with `install` (given its places) unless its switch's `mode` is 0, and says in one log
/// line whether it is on. Returns whether it is in.
fn put_in<S>(
    fix: &str,
    switch: &str,
    mode: &str,
    sites: Option<S>,
    install: impl FnOnce(S) -> Result<(), &'static str>,
) -> bool {
    if mode == "0" {
        tracing::info!("{fix}: off ({switch}=0)");
        return false;
    }
    match sites.ok_or("its places are not known for this build").and_then(install) {
        Ok(()) if mode == "count" => tracing::info!("{fix}: off, only counting ({switch}=count)"),
        Ok(()) => tracing::info!("{fix}: on ({switch}={mode})"),
        Err(why) => {
            tracing::warn!("{fix}: left out, although {switch}={mode}: {why}");
            return false;
        }
    }
    true
}

/// Where the functions of one fix find the title: its base and the fix's offsets.
struct Title<S: 'static> {
    base: AtomicUsize,
    sites: AtomicPtr<S>,
}

impl<S> Title<S> {
    const fn unset() -> Self {
        Self { base: AtomicUsize::new(0), sites: AtomicPtr::new(std::ptr::null_mut()) }
    }

    /// Set before any call goes to the fix's functions.
    fn set(&self, base: usize, sites: &'static S) {
        self.base.store(base, Relaxed);
        self.sites.store(std::ptr::from_ref(sites).cast_mut(), Release);
    }

    fn get(&self) -> (usize, &'static S) {
        let sites = self.sites.load(Acquire);
        assert!(!sites.is_null(), "a title fix's function ran before its fix was in place");
        // SAFETY: not null, so it came from `set`'s `&'static S`.
        (self.base.load(Relaxed), unsafe { &*sites })
    }
}

/// What a switch is set to: one of `words`, the first when it is not set. Anything else stops the
/// start, as every switch here must say what it does.
fn word(name: &str, value: Option<&str>, words: &'static [&'static str]) -> &'static str {
    let Some(value) = value else { return words[0] };
    match words.iter().find(|w| **w == value) {
        Some(w) => w,
        None => panic!("{name}={value}: one of {}", words.join(", ")),
    }
}

/// Sends each of `calls` to the function of ours beside it: all of them or none.
///
/// # Safety
/// `base` is the mapped title executable these offsets belong to, and no title code is running.
/// Each function takes and returns what the call's `target` does and keeps the Windows x64 rules.
unsafe fn redirect(base: usize, calls: &[(&Call, usize)]) -> Result<(), &'static str> {
    let stock: Vec<(usize, &[u8])> = calls.iter().map(|(c, _)| (c.rva, &c.bytes[..])).collect();
    // SAFETY: from the contract.
    unsafe { is_stock(base, &stock) }?;
    let first = calls.first().ok_or("no calls to redirect")?.0.rva;
    let mut block = Block::near(base + first).ok_or("no memory near the title's code")?;
    let mut new = Vec::with_capacity(calls.len());
    for (call, ours) in calls {
        let jump = block.jump(*ours).ok_or("no room near the title's code")?;
        new.push(call_rel(base + call.rva, jump).ok_or("our code is out of reach")?);
    }
    let patches: Vec<Patch> = calls
        .iter()
        .zip(&new)
        .map(|((c, _), new)| Patch { what: c.what, rva: c.rva, expect: &c.bytes, new })
        .collect();
    // SAFETY: from the contract; every place was checked above.
    unsafe { all_or_none(&patches, |rva, bytes| write_code(base + rva, bytes)) }?;
    block.keep();
    Ok(())
}

/// Whether the title has the stock bytes at each of `places` (offset, bytes).
///
/// # Safety
/// `base` is the mapped title executable these offsets belong to.
unsafe fn is_stock(base: usize, places: &[(usize, &[u8])]) -> Result<(), &'static str> {
    let same = places.iter().all(|(rva, bytes)| {
        // SAFETY: the offsets are inside the mapped code of this exact build (the contract).
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) == *bytes }
    });
    if same { Ok(()) } else { Err("the title's bytes are not the expected ones") }
}

/// Writes every patch or none: when one write fails, the ones before it are put back.
///
/// # Safety
/// `write` (offset, bytes; whether it wrote them) changes the title's code as [`redirect`] may.
unsafe fn all_or_none(patches: &[Patch], mut write: impl FnMut(usize, &[u8]) -> bool) -> Result<(), &'static str> {
    for (i, p) in patches.iter().enumerate() {
        if !write(p.rva, p.new) {
            let back = patches[..i].iter().all(|p| write(p.rva, p.expect));
            // Half a fix is a title nobody tested: better no start.
            assert!(back, "title fixes: {} could not be written, nor the ones before it put back", p.what);
            return Err("the title's code could not be written");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::testimage::TestImage;
    use super::*;

    /// `caller(x)` calls `add_one(x)`: our own code at made-up offsets, a second caller after it.
    const CALLER: &[u8] = &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xf7, 0x0f, 0, 0, 0x48, 0x83, 0xc4, 0x28, 0xc3];
    const CALLER_2: &[u8] = &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xf7, 0x0e, 0, 0, 0x48, 0x83, 0xc4, 0x28, 0xc3];
    const ADD_ONE: &[u8] = &[0x8d, 0x41, 0x01, 0xc3]; // lea eax, [rcx+1]; ret
    const CALL: Call = Call { what: "a call", rva: 0x1004, bytes: [0xe8, 0xf7, 0x0f, 0, 0], target: 0x2000 };
    const CALL_2: Call = Call { what: "another", rva: 0x1104, bytes: [0xe8, 0xf7, 0x0e, 0, 0], target: 0x2000 };

    fn image() -> TestImage {
        TestImage::new(0x4000, &[(0x1000, CALLER), (0x1100, CALLER_2), (0x2000, ADD_ONE)])
    }

    extern "system" fn times_ten(x: u32) -> u32 {
        x * 10
    }

    /// Sends both calls to `times_ten`.
    fn redirect_both(i: &TestImage) -> Result<(), &'static str> {
        let ours = times_ten as *const () as usize;
        // SAFETY: our own test code, which nothing runs meanwhile; `times_ten` has `ADD_ONE`'s type.
        unsafe { redirect(i.base(), &[(&CALL, ours), (&CALL_2, ours)]) }
    }

    #[test]
    fn a_redirected_call_runs_our_function() {
        let i = image();
        // SAFETY: `CALLER` takes and returns a `u32`; nothing else runs in the test image.
        let callers: [extern "system" fn(u32) -> u32; 2] =
            [0x1000, 0x1100].map(|at| unsafe { std::mem::transmute::<usize, _>(i.base() + at) });
        assert_eq!(callers.map(|c| c(7)), [8, 8], "stock");
        redirect_both(&i).unwrap();
        assert_eq!(callers.map(|c| c(7)), [70, 70]);
    }

    #[test]
    fn one_other_byte_anywhere_and_nothing_is_written() {
        for changed in [0x1004usize, 0x1008, 0x1104, 0x1108] {
            let i = image();
            i.write(changed, &[0x90]);
            let before = i.read(0, 0x4000);
            assert!(redirect_both(&i).is_err(), "{changed:#x}");
            assert!(i.read(0, 0x4000) == before, "{changed:#x}: something was written");
        }
    }

    #[test]
    fn a_failed_write_puts_the_earlier_ones_back() {
        let patches = [
            Patch { what: "one", rva: 0, expect: &[1], new: &[0xa1] },
            Patch { what: "two", rva: 1, expect: &[2], new: &[0xa2] },
            Patch { what: "three", rva: 2, expect: &[3], new: &[0xa3] },
        ];
        let mut code = [1u8, 2, 3];
        // SAFETY: the writer changes `code` only.
        let done = unsafe {
            all_or_none(&patches, |at, new| {
                let fails = new == [0xa3];
                if !fails {
                    code[at] = new[0];
                }
                !fails
            })
        };
        assert!(done.is_err());
        assert_eq!(code, [1, 2, 3]);
    }

    #[test]
    fn a_switch_is_one_of_its_words_and_off_when_unset() {
        const WORDS: &[&str] = &["0", "count", "fix"];
        assert_eq!(word("X", None, WORDS), "0");
        assert_eq!(word("X", Some("0"), WORDS), "0");
        assert_eq!(word("X", Some("fix"), WORDS), "fix");
        for wrong in ["", "1", "Fix", "fix "] {
            assert!(std::panic::catch_unwind(|| word("X", Some(wrong), WORDS)).is_err(), "{wrong:?}");
        }
    }
}
