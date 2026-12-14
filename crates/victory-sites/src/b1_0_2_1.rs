//! The Series X 1.0.2.1 executable.

use crate::{Build, Call, Patch, RangeAllocator, Site};





pub(crate) const BUILD: Build = Build {
    label: "Series X 1.0.2.1",
    key: "b99f876b74d4a77f",
    watchdog: WATCHDOG,
    range_allocator: Some(RANGE_ALLOCATOR),





    sites: SITES,
};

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

/// The title's range allocator (a 16-bit-indexed list of memory pieces). Found by Lightje and
/// DecayingEagle (VIctory-xmem issue #142); the offsets as in VIctory-xmem `range_allocator.rs`
/// (vMohammad24, a8df01c) and VIctory-xmem-bazzite `alloc_race.rs` (HioShan, d5d4534), both
/// GPL-3.0. Checked byte by byte on 2026-12-06 (docs/learnings/range-allocator-race.md): `target`
/// takes three register arguments (rcx, rdx, r8) and none on the stack and returns in rax; `take`
/// and `drop` take the lock object's address in rcx and are recursive.
const RANGE_ALLOCATOR: RangeAllocator = RangeAllocator {
    free_test: Patch {
        what: "range allocator: is_free_node takes no index from the sentinel up",
        // is_free_node is at +0xad52d0
        rva: 0xad52e2,
        // je +0x0a
        expect: &[0x74, 0x0a],
        // jbe +0x0a
        new: &[0x76, 0x0a],
    },
    call: 0x82cd41,
    call_what: "range allocator: +0xbc0380 runs under the allocator's lock",
    // call +0xbc0380
    call_bytes: [0xe8, 0x3a, 0x36, 0x39, 0x00],
    target: 0xbc0380,
    lock: 0x76b8e70,
    take: 0x4b40,
    drop: 0x4d9dab0,
};





const SITES: &[Site] = &[];
