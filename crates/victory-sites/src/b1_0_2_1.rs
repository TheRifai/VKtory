//! The Series X 1.0.2.1 executable.

use crate::{Build, FrameRate, Patch, RangeAllocator, Site, Window};

pub(crate) const BUILD: Build = Build {
    label: "Series X 1.0.2.1",
    key: "b99f876b74d4a77f",
    watchdog: WATCHDOG,
    range_allocator: Some(RANGE_ALLOCATOR),
    frame_rate: Some(FRAME_RATE),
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

/// The title's frame rate. The three stretches are PengVIn's (`pengvin-loader` `frame_rate.rs`, 4789c53),
/// GPL-3.0; the bytes, the timers and their format checked in the executable on 2026-12-15
/// (docs/learnings/present.md, "Lifting the title's 30 fps limit").
const FRAME_RATE: FrameRate = FrameRate {
    reads: [
        Window {
            what: "frame rate: the frame time, first place",
            rva: 0x1e0fc62,
            bytes: &[
                0x8b, 0x87, 0x10, 0x02, 0x00, 0x00, 0xba, 0xe8, 0x03, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x0d, 0x9f,
                0xa1, 0x34, 0x04, 0xb9, 0xe8, 0x03, 0x00, 0x00, 0x3d, 0xe8, 0x03, 0x00, 0x00, 0x0f, 0x42, 0xd0,
                0x85, 0xc0, 0x0f, 0x44, 0xd1, 0xc5, 0xea, 0x2a, 0xc2, 0xc5, 0xf2, 0x5e, 0xc0, 0xc4, 0xe1, 0xfa,
                0x2c, 0xc0, 0x89, 0x05, 0x12, 0x88, 0xae, 0x07,
            ],
        },
        Window {
            what: "frame rate: the frame time, second place",
            rva: 0x224359a,
            bytes: &[
                0x8b, 0x86, 0x10, 0x02, 0x00, 0x00, 0xba, 0xe8, 0x03, 0x00, 0x00, 0xc5, 0xfa, 0x10, 0x0d, 0x67,
                0x68, 0xf1, 0x03, 0xb9, 0xe8, 0x03, 0x00, 0x00, 0x3d, 0xe8, 0x03, 0x00, 0x00, 0x0f, 0x42, 0xd0,
                0x85, 0xc0, 0x0f, 0x44, 0xd1, 0xb1, 0xff, 0xc5, 0xea, 0x2a, 0xc2, 0xc5, 0xf2, 0x5e, 0xc0, 0xc4,
                0xe1, 0xfa, 0x2c, 0xc0, 0x89, 0x05, 0xd8, 0x4e, 0x6b, 0x07,
            ],
        },
    ],
    step: Window {
        what: "frame rate: the clock's shortest step",
        rva: 0x2241fdb,
        bytes: &[
            0x83, 0xb8, 0x10, 0x02, 0x00, 0x00, 0x00, 0x74, 0x12, 0xe8, 0xc7, 0xa1, 0xe0, 0x02, 0x8b, 0x80,
            0x10, 0x02, 0x00, 0x00, 0xc4, 0xe1, 0xfa, 0x2a, 0xc0,
        ],
    },
    shortest_step: 0x6849844,
    game_timer: 0xabbef40,
    unlimited_timer: 0x74fa558,
    world_clock: 0xab5cdc0,
};

const SITES: &[Site] = &[];
