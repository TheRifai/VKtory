//! The Series X 1.0.2.1 executable.

use crate::{Build, Call, Patch, RangeAllocator, Site};

use crate::TintLookup;

use crate::WeatherFix;

use crate::RainRange;

use crate::{BlockTaker, FrameBlocks};

pub(crate) const BUILD: Build = Build {
    label: "Series X 1.0.2.1",
    key: "b99f876b74d4a77f",
    watchdog: WATCHDOG,
    range_allocator: Some(RANGE_ALLOCATOR),

    tint_lookup: Some(TINT_LOOKUP),

    weather: Some(WEATHER),

    rain_range: Some(RAIN_RANGE),

    frame_blocks: Some(FRAME_BLOCKS),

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

/// The tint lookup. Found by SovietBearz0r (ReVIctory `tint_lookup.rs`, 40a51110, after larp #553),
/// GPL-3.0. Checked in the executable on 2026-12-14 (docs/learnings/title-bug-fixes.md).
const TINT_LOOKUP: TintLookup = TintLookup {
    step: 0x50eb9d1,
    // inc eax; jmp 0x50eb80f
    step_bytes: [0xff, 0xc0, 0xe9, 0x37, 0xfe, 0xff, 0xff],
    head: 0x50eb80f,
    exit: 0x50eb910,
    // add rsp, 0x28; pop rbx, rbp, rdi, rsi, r12, r13, r14, r15; ret
    exit_bytes: [
        0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3,
    ],
};

/// The weather schedule. Found by Tim-van-Oudheusden (VIctory-xmem `weather.rs`, def1129, after PengVIn
/// #1209; first leads sov87/larp-weather-fix 4a675df), GPL-3.0. Every call, its arguments and the
/// variables checked in the executable on 2026-12-14 (docs/learnings/title-bug-fixes.md).
const WEATHER: WeatherFix = WeatherFix {
    release_look: Call { what: "weather: the release adds the time offset to its look", rva: 0x2371c86, bytes: [0xe8, 0x25, 0xb3, 0xe3, 0x02], target: 0x51acfb0 },
    release_second_look: Call { what: "weather: the same for its second look", rva: 0x2371ceb, bytes: [0xe8, 0xc0, 0xb2, 0xe3, 0x02], target: 0x51acfb0 },
    look_ahead: Call { what: "weather: a look ahead adds the time offset", rva: 0x2370e5a, bytes: [0xe8, 0x21, 0x04, 0x21, 0xff], target: 0x1581280 },
    hold_date: Call { what: "weather: the hold's end is on the calendar's day", rva: 0x2371df3, bytes: [0xe8, 0xa8, 0x18, 0xca, 0x00], target: 0x30136a0 },
    hold_compare: Call { what: "weather: the hold's end is measured from the calendar's clock", rva: 0x2371e02, bytes: [0xe8, 0x49, 0xb1, 0xe3, 0x02], target: 0x51acf50 },
    day_before: Call { what: "weather: the day before day 0 is the last one", rva: 0x15813ee, bytes: [0xe8, 0x0d, 0xfb, 0xde, 0x00], target: 0x2370f00 },
    clear_lasting: Call { what: "weather: clearing also clears the lasting flag", rva: 0x3e8348a, bytes: [0xe8, 0x81, 0x50, 0x03, 0x00], target: 0x3eb8510 },
    add_days: 0x51ad0a0,
    set_date: 0x51acd40,
    clock: 0xab5cdc0,
    day_offset: 0xab46140,
    time_offset: 0xab46144,
    forced: 0xab461cc,
    lasting: 0xab461c5,
    calendar_rules: 0xab46538,
};

/// The rain's height range. Found by gamingwithhomie (larp `rainrange.rs`) and in Mandy
/// `title_fixes.rs` (e620718e4), both GPL-3.0; the draws' call is ours. Checked in the executable on
/// 2026-12-14 (docs/learnings/title-bug-fixes.md).
const RAIN_RANGE: RainRange = RainRange {
    copy_view: Call { what: "rain: save the range with the view", rva: 0x200e0ce, bytes: [0xe8, 0x8d, 0x24, 0xf3, 0x03], target: 0x5f40560 },
    draw_view: Call { what: "rain: note the draws of a copy", rva: 0x32987fe, bytes: [0xe8, 0xdd, 0xb6, 0xd6, 0x01], target: 0x5003ee0 },
    build_low: Call { what: "rain: the low end of the build's range", rva: 0x359defd, bytes: [0xe8, 0x2e, 0xb5, 0xc0, 0xfd], target: 0x11a9430 },
    build_high: Call { what: "rain: the high end of the build's range", rva: 0x359df10, bytes: [0xe8, 0x1b, 0xb5, 0xc0, 0xfd], target: 0x11a9430 },
    view: 0x7c0,
    range: 0xf50,
};

/// The frame's blocks of view descriptors. First pointed at by HioShan (VIctory-xmem-bazzite f70e028),
/// GPL-3.0; the calls are ours. Checked in the executable on 2026-12-14 (docs/learnings/title-bug-fixes.md).
const FRAME_BLOCKS: FrameBlocks = FrameBlocks {
    takers: [
        BlockTaker {
            take: Call { what: "frame blocks: count a block taken", rva: 0x4a45, bytes: [0xe8, 0x26, 0x6a, 0xe9, 0x04], target: 0x4e9b470 },
            share: [
                Call { what: "frame blocks: time the wait for a share", rva: 0x4a14, bytes: [0xe8, 0x37, 0x30, 0x03, 0x00], target: 0x37a50 },
                Call { what: "frame blocks: time the second wait for a share", rva: 0x4ad2, bytes: [0xe8, 0x79, 0x2f, 0x03, 0x00], target: 0x37a50 },
            ],
            wait_begins: Call { what: "frame blocks: a wait for a free block begins", rva: 0x4aec, bytes: [0xe8, 0xaf, 0x57, 0x10, 0x00], target: 0x10a2a0 },
            after_sleep: Call { what: "frame blocks: time the wait for a free block", rva: 0x4b09, bytes: [0xe8, 0xb2, 0x55, 0x10, 0x00], target: 0x10a0c0 },
        },
        BlockTaker {
            take: Call { what: "frame blocks: count a block taken", rva: 0x31c25, bytes: [0xe8, 0x36, 0x6d, 0x08, 0x05], target: 0x50b8960 },
            share: [
                Call { what: "frame blocks: time the wait for a share", rva: 0x31bf4, bytes: [0xe8, 0x57, 0x5e, 0x00, 0x00], target: 0x37a50 },
                Call { what: "frame blocks: time the second wait for a share", rva: 0x31cb9, bytes: [0xe8, 0x92, 0x5d, 0x00, 0x00], target: 0x37a50 },
            ],
            wait_begins: Call { what: "frame blocks: a wait for a free block begins", rva: 0x31cd3, bytes: [0xe8, 0xc8, 0x85, 0x0d, 0x00], target: 0x10a2a0 },
            after_sleep: Call { what: "frame blocks: time the wait for a free block", rva: 0x31ceb, bytes: [0xe8, 0xd0, 0x83, 0x0d, 0x00], target: 0x10a0c0 },
        },
    ],
    made: 0x75df1c8,
};

const SITES: &[Site] = &[];
