//! Compatibility hooks for known title builds, applied by default: the watchdog hooks always,
//! the range allocator fixes unless `VICTORY_ALLOC_LOCK=0`.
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
///    now goes to a stub that holds the lock (recursive: `+0x4b40` takes the lock object at
///    `+0x76b8e70`, `+0x4d9dab0` drops it; the stub passes the object's address in rcx, not its
///    contents) across the whole function.
/// 2. `is_free_node` (`+0xad52d0`) takes index 0xffff for a free node: its `je` after the
///    sentinel test becomes `jbe`, so no index from the sentinel up is free. It only acts on a
///    list that is already damaged, so it can hide damage the lock did not prevent; it is kept
///    because every gate run (200 loads, the soak, the A/B/B/A) had both fixes, and dropping it
///    needs its own off/on loads.
///
/// ABI facts the stub relies on (checked byte by byte on 2026-12-06,
/// docs/learnings/range-allocator-race.md): `+0xbc0380` takes three register arguments
/// (rcx, rdx, r8) and none on the stack, and returns its result in rax; `+0x4b40` and `+0x4d9dab0`
/// take the lock object's address in rcx and are recursive, so `+0xbc0380` taking the same lock
/// inside is safe and no new lock order appears.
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

/// `VICTORY_ALLOC_LOCK`: on by default, `0` is the way back (`0` or `1`, anything else stops the
/// start). Read in this one place, once per start (only the title's executable gets here).
/// Owner: the boat-load hang (a worker spinning at title+0xad522d or +0x2626867 on a range list
/// closed into a ring) and the -1 link crash (title+0x2626911); issue #62 and
/// VIctory-xmem issue #142. Gate: off 6 hangs in 200 boat loads, on 0 in 200 (PR #53).
/// Reason: the way back while the fix is new. Removal: the switch goes (the fix stays as plain
/// code) after two weeks of default-on runs with no allocator hang (a hang whose top frame is in
/// +0xad5200..+0xad524f or +0x2626860..+0x2626980).
fn alloc_lock_wanted() -> bool {
    match std::env::var("VICTORY_ALLOC_LOCK").as_deref() {
        Ok("0") => false,
        Err(_) | Ok("1") => true,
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

/// Unwind information for the stub (`UNWIND_INFO`, version 1): a 7-byte prologue that is one
/// `sub rsp, 0x88` (`UWOP_ALLOC_LARGE`, size / 8 in the next slot, as 0x88 is over 128). Without
/// it a stack walk from inside `+0xbc0380` stops at the stub and every caller above is lost.
const STUB_UNWIND: [u8; 8] = [
    0x01, // version 1, no flags
    0x07, // prologue size
    0x02, // two code slots
    0x00, // no frame register
    0x07, // the slot applies after the prologue's 7 bytes
    0x01, // UWOP_ALLOC_LARGE, op info 0: size / 8 in the next slot
    0x11, 0x00, // 0x88 / 8
];

/// Where the stub, its unwind information and its function-table entry sit in the stub block.
#[derive(Debug, PartialEq)]
struct StubLayout {
    unwind: usize,
    table: usize,
    len: usize,
}

fn stub_layout(code_len: usize) -> StubLayout {
    let unwind = code_len.next_multiple_of(16);
    let table = unwind + STUB_UNWIND.len().next_multiple_of(16);
    StubLayout { unwind, table, len: table + 12 }
}

/// The `RUNTIME_FUNCTION` entry (begin, end, unwind, each relative to the block) for a stub of
/// `code_len` bytes at the block's start.
fn stub_table(code_len: usize) -> [u8; 12] {
    let l = stub_layout(code_len);
    let mut t = [0u8; 12];
    t[4..8].copy_from_slice(&(code_len as u32).to_le_bytes());
    t[8..].copy_from_slice(&(l.unwind as u32).to_le_bytes());
    t
}

/// Writes `code` at the start of the block `m`, with its unwind information and table entry
/// (`stub_layout`), and registers the entry: whether the registration took.
///
/// # Safety
/// `m` is writable memory of ours, at least `stub_layout(code.len()).len` bytes, that stays mapped
/// for the rest of the process and that nothing runs yet.
unsafe fn install_stub(m: *mut u8, code: &[u8]) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_RUNTIME_FUNCTION_ENTRY, RtlAddFunctionTable};
    let l = stub_layout(code.len());
    let table = stub_table(code.len());
    // SAFETY: from the contract; the three pieces do not overlap (`stub_layout`).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), m, code.len());
        std::ptr::copy_nonoverlapping(STUB_UNWIND.as_ptr(), m.add(l.unwind), STUB_UNWIND.len());
        std::ptr::copy_nonoverlapping(table.as_ptr(), m.add(l.table), table.len());
        RtlAddFunctionTable(m.add(l.table) as *const IMAGE_RUNTIME_FUNCTION_ENTRY, 1, m as u64)
    }
}

/// Both fixes or neither: the call bytes for the lock fix, or why none is applied. `free_now` and
/// `call_now` are the bytes at the two patch sites, `stub_at` the stub memory, if any was found.
fn both_or_neither(free_now: &[u8], call_now: &[u8], stub_at: Option<usize>, at: usize) -> Result<[u8; 5], &'static str> {
    if free_now != ALLOC_FREE_TEST.expect {
        return Err("the free-node test's bytes are not the expected ones");
    }
    if call_now != ALLOC_CALL_BYTES {
        return Err("the allocator call's bytes are not the expected ones");
    }
    let stub_at = stub_at.ok_or("no memory near the image for the lock stub")?;
    call_rel(at, stub_at).ok_or("the lock stub is out of reach")
}

/// Applies the two range-allocator fixes, both or neither, unless `VICTORY_ALLOC_LOCK=0`.
/// Returns how many applied (0 or 2; 1 only if a page protection change fails half way).
///
/// # Safety
/// As `disarm_watchdog`, and `base` is the title's executable (not a DLL).
pub(crate) unsafe fn alloc_lock(base: usize, hash: &blake3::Hash) -> usize {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, PAGE_EXECUTE_READ, VirtualFree};
    if !alloc_lock_wanted() {
        return 0;
    }
    if !hash.to_hex().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("this title build is not 1.0.2.1: the range allocator fixes are left out");
        return 0;
    }
    let at = base + ALLOC_CALL;
    // SAFETY: both offsets are inside the mapped .text of this exact build.
    let (free_now, call_now) = unsafe {
        (
            std::slice::from_raw_parts((base + ALLOC_FREE_TEST.rva) as *const u8, ALLOC_FREE_TEST.expect.len()),
            std::slice::from_raw_parts(at as *const u8, ALLOC_CALL_BYTES.len()),
        )
    };
    let stub_at = crate::console_insn::near(at);
    let call = match both_or_neither(free_now, call_now, stub_at, at) {
        Ok(call) => call,
        Err(why) => {
            if let Some(m) = stub_at {
                // SAFETY: our own block from `near`, never used.
                unsafe { VirtualFree(m as _, 0, MEM_RELEASE) };
            }
            tracing::warn!("range allocator fixes left out (both): {why}");
            return 0;
        }
    };
    let stub_at = stub_at.expect("both_or_neither checked it");
    let code = alloc_stub(base);
    // SAFETY: fresh memory of ours (`near`, STUBS_LEN bytes, read-write-execute) that nothing runs
    // yet; then the whole block is made execute-read. No title code runs yet.
    unsafe {
        if !install_stub(stub_at as *mut u8, &code) {
            tracing::warn!("range allocator: no unwind information for the lock stub; stack walks stop there");
        }
        let mut old = 0;
        if VirtualProtect(stub_at as _, crate::console_insn::STUBS_LEN, PAGE_EXECUTE_READ, &mut old) == 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "range allocator: the lock stub stays read-write-execute");
        }
    }
    let p = Patch { what: "range allocator: +0xbc0380 runs under the allocator's lock", rva: ALLOC_CALL, expect: &ALLOC_CALL_BYTES, new: &call };
    // SAFETY: forwarded from this function's contract; `apply` compares the bytes again first.
    unsafe { usize::from(apply(base, &ALLOC_FREE_TEST)) + usize::from(apply(base, &p)) }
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
    fn the_stub_unwind_information_matches_its_prologue() {
        let c = alloc_stub(0x1_4000_0000);
        // The prologue is exactly the 7-byte `sub rsp, 0x88` the unwind codes describe.
        assert_eq!(STUB_UNWIND[1], 7);
        assert_eq!(&c[..7], &[0x48, 0x81, 0xec, 0x88, 0, 0, 0]);
        assert_eq!(u16::from_le_bytes([STUB_UNWIND[6], STUB_UNWIND[7]]) as usize * 8, 0x88);
        assert_eq!(STUB_UNWIND[2] as usize * 2 + 4, STUB_UNWIND.len(), "slot count");
        let l = stub_layout(c.len());
        assert_eq!(l.unwind % 4, 0, "UNWIND_INFO is 4-aligned");
        assert_eq!(l.table % 4, 0);
        assert!(l.unwind >= c.len() && l.table >= l.unwind + STUB_UNWIND.len());
        assert!(l.len <= crate::console_insn::STUBS_LEN);
        let t = stub_table(c.len());
        let word = |i: usize| u32::from_le_bytes(t[i..i + 4].try_into().unwrap()) as usize;
        assert_eq!((word(0), word(4), word(8)), (0, c.len(), l.unwind));
    }

    /// Windows accepts the table: a lookup inside the stub finds it, with the stub's bounds.
    #[test]
    fn windows_finds_the_stub_unwind_information() {
        use windows_sys::Win32::System::Diagnostics::Debug::{RtlDeleteFunctionTable, RtlLookupFunctionEntry};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let code = alloc_stub(0x1_4000_0000);
        // SAFETY: a fresh block of ours, freed at the end; the stub is never run.
        unsafe {
            let m = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as *mut u8;
            assert!(!m.is_null());
            assert!(install_stub(m, &code));
            let mut image = 0u64;
            let f = RtlLookupFunctionEntry(m as u64 + 0x30, &mut image, std::ptr::null_mut());
            assert!(!f.is_null(), "no entry found inside the stub");
            assert_eq!(image, m as u64);
            assert_eq!(((*f).BeginAddress, (*f).EndAddress), (0, code.len() as u32));
            assert!(RtlLookupFunctionEntry(m as u64 + code.len() as u64, &mut image, std::ptr::null_mut()).is_null());
            assert!(RtlDeleteFunctionTable(f));
            VirtualFree(m as _, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn the_alloc_fixes_apply_both_or_neither() {
        let base = 0x1_4000_0000usize;
        let at = base + ALLOC_CALL;
        let near = Some(base + 0x0910_0000);
        let (free, call) = (ALLOC_FREE_TEST.expect, &ALLOC_CALL_BYTES[..]);
        assert!(both_or_neither(free, call, near, at).is_ok());
        assert!(both_or_neither(ALLOC_FREE_TEST.new, call, near, at).is_err(), "free test changed");
        assert!(both_or_neither(free, &[0x90; 5], near, at).is_err(), "call changed");
        assert!(both_or_neither(free, call, None, at).is_err(), "no stub memory");
        assert!(both_or_neither(free, call, Some(at + (3usize << 31)), at).is_err(), "out of reach");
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
