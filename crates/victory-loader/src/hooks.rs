//! Opt-in compatibility hooks for known title builds.
//!
//! Only per-build offsets and short byte signatures live here (asset policy:
//! nothing of the title itself). Every hook checks the build's hash and the
//! exact bytes it replaces, and does nothing otherwise.

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// First 16 hex digits of the BLAKE3 of the Series X 1.0.2.1 executable.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// One code patch: `rva` must hold exactly `expect` before `new` is written.
struct Patch<'a> {
    what: &'static str,
    rva: usize,
    expect: &'a [u8],
    new: &'a [u8],
}

/// The title's watchdog thread ends the process on purpose when its main
/// thread has not advanced for about 30 one-second ticks. Two places do it:
/// the handler it calls (`mov dword ptr [0], imm32`) and, when the handler
/// returns or is unset, a fallback right after the call (`mov dword ptr [0],
/// 0; int3`). Jumping over the whole block returns the loop to its normal
/// path; the first patch makes the handler harmless if something else calls it.
const WATCHDOG: &[Patch<'static>] = &[
    Patch {
        what: "watchdog: skip the call and the fallback fault",
        rva: 0x2215c27,
        // mov rax, [rip + disp32] (the handler pointer)
        expect: &[0x48, 0x8B, 0x05, 0x1A, 0x07, 0xFA, 0x04],
        // jmp +0x18 (to the loop's normal continuation), then NOPs
        new: &[0xEB, 0x18, 0x90, 0x90, 0x90, 0x90, 0x90],
    },
    Patch {
        what: "watchdog: handler's deliberate fault",
        rva: 0x23cf683,
        expect: &[0xC7, 0x04, 0x25, 0, 0, 0, 0, 0x21, 0xD4, 0x8B, 0x4D],
        // an eleven-byte NOP
        new: &[0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0],
    },
];

/// The title's range allocator (a 16-bit-indexed list of memory pieces): two fixes for the race
/// behind the boat-load spin (title+0xad522d, a list closed into a ring) and the crashes on a -1
/// link. Found by Lightje and DecayingEagle (VIctory-xmem issue #142); adapted from
/// VIctory-xmem `range_allocator.rs` (vMohammad24, a8df01c) and VIctory-xmem-bazzite
/// `alloc_race.rs` (HioShan, d5d4534), both GPL-3.0.
///
/// 1. `+0xbc0380` checks a slot's sizes without the allocator's lock and then frees and allocates
///    its ranges, each step taking and dropping the lock. Two workers on one slot both allocate,
///    and the second overwrites the first's live node. Its only caller (`call` at `+0x82cd41`)
///    now goes to a stub that holds the lock (recursive: `+0x4b40` takes `[+0x76b8e70]`,
///    `+0x4d9dab0` drops it) across the whole function.
/// 2. `is_free_node` (`+0xad52d0`) takes index 0xffff for a free node: its `je` after the
///    sentinel test becomes `jbe`, so no index from the sentinel up is free.
const ALLOC_FREE_TEST: Patch<'static> = Patch {
    what: "range allocator: is_free_node takes no index from the sentinel up",
    rva: 0xad52e2,
    expect: &[0x74, 0x0a],
    new: &[0x76, 0x0a],
};
const ALLOC_CALL: usize = 0x82cd41;
const ALLOC_CALL_BYTES: [u8; 5] = [0xe8, 0x3a, 0x36, 0x39, 0x00];
const ALLOC_TARGET: usize = 0xbc0380;
const ALLOC_LOCK: usize = 0x76b8e70;
const ALLOC_TAKE: usize = 0x4b40;
const ALLOC_DROP: usize = 0x4d9dab0;

/// `VICTORY_ALLOC_LOCK=1` (A/B, default off until the boat-load and soak gates pass; read once;
/// `0` or `1`, anything else stops the start).
/// Owner: the boat-load hang (a worker stuck at title+0xad522d) and the -1 link crash
/// (title+0x2626911); VIctory-xmem issue #142.
/// Reason: off/on runs measure the fix. Default on, then remove the switch, once the gates pass.
fn alloc_lock_wanted() -> bool {
    match std::env::var("VICTORY_ALLOC_LOCK").as_deref() {
        Err(_) | Ok("0") => false,
        Ok("1") => true,
        Ok(v) => panic!("VICTORY_ALLOC_LOCK={v}: 0 or 1"),
    }
}

/// The stub the allocator's call goes to: takes the lock, calls `+0xbc0380` with the caller's
/// argument registers (rcx, rdx, r8, r9, xmm0-xmm3 kept across the lock call), drops the lock and
/// returns its rax. Windows x64: entry rsp is 8 mod 16, so 0x88 bytes of frame keep every call
/// 16-aligned and give each callee its shadow space.
fn alloc_stub(base: usize) -> Vec<u8> {
    let imm = |v: usize| (v as u64).to_le_bytes();
    let call_abs = |c: &mut Vec<u8>, to: usize| {
        c.extend_from_slice(&[0x48, 0xb8]); // mov rax, imm64
        c.extend_from_slice(&imm(to));
        c.extend_from_slice(&[0xff, 0xd0]); // call rax
    };
    let lock_rcx = |c: &mut Vec<u8>| {
        c.extend_from_slice(&[0x48, 0xb9]); // mov rcx, imm64
        c.extend_from_slice(&imm(base + ALLOC_LOCK));
    };
    let mut c = Vec::with_capacity(160);
    c.extend_from_slice(&[0x48, 0x81, 0xec, 0x88, 0, 0, 0]); // sub rsp, 0x88
    let save: [&[u8]; 8] = [
        &[0x48, 0x89, 0x4c, 0x24, 0x20], // mov [rsp+0x20], rcx
        &[0x48, 0x89, 0x54, 0x24, 0x28], // mov [rsp+0x28], rdx
        &[0x4c, 0x89, 0x44, 0x24, 0x30], // mov [rsp+0x30], r8
        &[0x4c, 0x89, 0x4c, 0x24, 0x38], // mov [rsp+0x38], r9
        &[0x0f, 0x11, 0x44, 0x24, 0x48], // movups [rsp+0x48], xmm0
        &[0x0f, 0x11, 0x4c, 0x24, 0x58], // movups [rsp+0x58], xmm1
        &[0x0f, 0x11, 0x54, 0x24, 0x68], // movups [rsp+0x68], xmm2
        &[0x0f, 0x11, 0x5c, 0x24, 0x78], // movups [rsp+0x78], xmm3
    ];
    save.iter().for_each(|i| c.extend_from_slice(i));
    lock_rcx(&mut c);
    call_abs(&mut c, base + ALLOC_TAKE);
    // The same instructions with the load forms: `mov r, [m]` is 0x8b, `movups x, [m]` 0x10.
    for i in save {
        let mut l = i.to_vec();
        l[1] = if l[0] == 0x0f { 0x10 } else { 0x8b };
        c.extend_from_slice(&l);
    }
    call_abs(&mut c, base + ALLOC_TARGET);
    c.extend_from_slice(&[0x48, 0x89, 0x44, 0x24, 0x40]); // mov [rsp+0x40], rax
    lock_rcx(&mut c);
    call_abs(&mut c, base + ALLOC_DROP);
    c.extend_from_slice(&[0x48, 0x8b, 0x44, 0x24, 0x40]); // mov rax, [rsp+0x40]
    c.extend_from_slice(&[0x48, 0x81, 0xc4, 0x88, 0, 0, 0]); // add rsp, 0x88
    c.push(0xc3); // ret
    c
}

/// `call rel32` at `at` to `to`, if it reaches.
fn call_rel(at: usize, to: usize) -> Option<[u8; 5]> {
    let rel = i32::try_from(to as i64 - (at as i64 + 5)).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe8, a, b, c, d])
}

/// Applies the range-allocator fixes when `VICTORY_ALLOC_LOCK=1`. Returns how many applied (0-2).
///
/// # Safety
/// As `disarm_watchdog`.
pub(crate) unsafe fn alloc_lock(base: usize, hash: &blake3::Hash) -> usize {
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
    if !alloc_lock_wanted() {
        return 0;
    }
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("VICTORY_ALLOC_LOCK=1 is set but this is another build: the allocator is left as it is");
        return 0;
    }
    // SAFETY: forwarded from this function's contract.
    let mut n = usize::from(unsafe { apply(base, &ALLOC_FREE_TEST) });
    let at = base + ALLOC_CALL;
    let Some(stub_at) = crate::console_insn::near(at) else {
        tracing::warn!("range allocator: no memory near the image for the lock stub; the lock fix is left out");
        return n;
    };
    let Some(call) = call_rel(at, stub_at) else {
        tracing::warn!("range allocator: the lock stub is out of reach; the lock fix is left out");
        return n;
    };
    let code = alloc_stub(base);
    // SAFETY: fresh memory of ours (`near`, 64 KiB, read-write-execute), written, then made
    // execute-read; no title code runs yet.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub_at as *mut u8, code.len());
        let mut old = 0;
        VirtualProtect(stub_at as _, code.len(), PAGE_EXECUTE_READ, &mut old);
    }
    let p = Patch { what: "range allocator: +0xbc0380 runs under the allocator's lock", rva: ALLOC_CALL, expect: &ALLOC_CALL_BYTES, new: &call };
    // SAFETY: forwarded from this function's contract; `apply` compares the bytes first.
    n += usize::from(unsafe { apply(base, &p) });
    n
}

/// Applies the watchdog patches whose bytes match. Returns how many applied.
///
/// # Safety
/// `base` is the mapped image whose original BLAKE3 is `hash`, and no title
/// code is running yet.
pub(crate) unsafe fn disarm_watchdog(base: usize, hash: &blake3::Hash) -> usize {
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        return 0;
    }
    WATCHDOG
        .iter()
        // SAFETY: forwarded from this function's contract.
        .filter(|p| unsafe { apply(base, p) })
        .count()
}

/// # Safety
/// See `disarm_watchdog`.
unsafe fn apply(base: usize, p: &Patch) -> bool {
    let at = (base + p.rva) as *mut u8;
    // SAFETY: the offset is inside the mapped .text of this exact build.
    let now = unsafe { std::slice::from_raw_parts(at, p.expect.len()) };
    if now != p.expect || p.new.len() != p.expect.len() {
        tracing::warn!(what = p.what, "hook skipped: the bytes are not the expected ones");
        return false;
    }
    let mut old = 0;
    // SAFETY: changing the protection of those bytes only, restored below.
    if unsafe { VirtualProtect(at as _, p.new.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: writable now; the bytes are the ones checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(p.new.as_ptr(), at, p.new.len());
        VirtualProtect(at as _, p.new.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, p.new.len());
    }
    tracing::info!(what = p.what, "hook applied");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fixed patches replace as many bytes as they check, and change something.
    #[test]
    fn patch_tables_are_well_formed() {
        for p in WATCHDOG.iter().chain([&ALLOC_FREE_TEST]) {
            assert_eq!(p.expect.len(), p.new.len(), "{}", p.what);
            assert_ne!(p.expect, p.new, "{}", p.what);
        }
    }

    #[test]
    fn the_alloc_stub_keeps_the_stack_aligned_and_reaches_its_targets() {
        let base = 0x1_4000_0000usize;
        let c = alloc_stub(base);
        assert_eq!(&c[..7], &[0x48, 0x81, 0xec, 0x88, 0, 0, 0]);
        assert_eq!((8 + 0x88) % 16, 0, "entry rsp is 8 mod 16");
        assert_eq!(&c[c.len() - 8..], &[0x48, 0x81, 0xc4, 0x88, 0, 0, 0, 0xc3]);
        for v in [ALLOC_LOCK, ALLOC_TAKE, ALLOC_TARGET, ALLOC_DROP] {
            let b = ((base + v) as u64).to_le_bytes();
            assert!(c.windows(8).any(|w| w == b), "{v:#x}");
        }
        // The arguments come back from where they were saved.
        assert!(c.windows(5).any(|w| w == [0x4c, 0x8b, 0x44, 0x24, 0x30]), "mov r8, [rsp+0x30]");
        assert!(c.windows(5).any(|w| w == [0x0f, 0x10, 0x5c, 0x24, 0x78]), "movups xmm3, [rsp+0x78]");
    }

    #[test]
    fn the_alloc_call_reaches_or_says_no() {
        let base = 0x1_4000_0000usize;
        let at = base + ALLOC_CALL;
        let c = call_rel(at, base + 0x0910_0000).unwrap();
        let rel = i32::from_le_bytes([c[1], c[2], c[3], c[4]]) as i64;
        assert_eq!(c[0], 0xe8);
        assert_eq!(at as i64 + 5 + rel, (base + 0x0910_0000) as i64);
        // The original call's own bytes go to +0xbc0380.
        let rel = i32::from_le_bytes(ALLOC_CALL_BYTES[1..].try_into().unwrap()) as usize;
        assert_eq!(ALLOC_CALL + 5 + rel, ALLOC_TARGET);
        assert!(call_rel(at, at + (3usize << 31)).is_none());
    }
}
