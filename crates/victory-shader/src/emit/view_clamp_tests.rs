//! The view clamp on vkback's host (`set_vkback_host`): view indices clamp to the reserve slot past the
//! title's views (`VKBACK_HEAP_SLOTS`), raw twin indices to the buffer family's last slot, and with the
//! count on (`VICTORY_VIEW_PAST_COUNT=1`, off by default) compute programs count the indices that
//! reach the reserve (`view_past.rs`). Cross-platform: only the
//! lowering is checked (`size_tests` runs a picked raw buffer on the card, on Windows).

use super::lower;
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

/// The program: a table at s[2:3] with a UAV at dword 16; it picks a buffer from the view heap
/// (s[6:7] from s1) at byte `at` (heap index `at / 32`), reads it as raw bytes, and stores two dwords
/// to the table's UAV.
fn picked_raw_program(at: u32) -> Vec<u32> {
    vec![
        0xBE82_0300, // s_mov_b32 s2, s0
        0xBE83_0380, // s_mov_b32 s3, 0
        0xF408_0501, // s_load_dwordx4 s[20:23], s[2:3], 64
        0xFA00_0040,
        0xBE86_0301, // s_mov_b32 s6, s1
        0xBE87_0380, // s_mov_b32 s7, 0
        0xBE8C_03FF, // s_mov_b32 s12, at
        at,
        0xF408_0203, // s_load_dwordx4 s[8:11], s[6:7], s12
        0x1800_0000,
        0xE030_0004, // buffer_load_dword v5, off, s[8:11], 0 offset:4
        0x8002_0500,
        0x7E0A_0505, // v_readfirstlane_b32 s5, v5
        0xBE84_0380, // s_mov_b32 s4, 0
        0x7E08_0204, // v_mov_b32 v4, s4
        0x7E0A_0205, // v_mov_b32 v5, s5
        0xE070_0000, // buffer_store_dword v4, off, s[20:23], 0
        0x8005_0400,
        0xE070_0004, // buffer_store_dword v5, off, s[20:23], 0 offset:4
        0x8005_0500,
        0xBF81_0000, // s_endpgm
    ]
}

/// Lowers [`picked_raw_program`] (compute) with raw twins from `first` and the view
/// heap's limit `heap_limit`, for this thread only.
fn lower_picked_raw(first: u32, heap_limit: u32, at: u32) -> lower::Lowered {
    let param = |root, user_data| RootParam { root, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data, slot: 0 };
    let range = |kind, table_offset_dwords, dwords| UsedResource { kind, root: RootType::Table, table_offset_dwords, lower_bound: 0, stride: 0, dwords, user_data: 0, slot: 0 };
    let code = picked_raw_program(at);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![param(RootType::Table, 0), param(RootType::ResourceHeap, 1)],
        used: vec![range(ResourceType::Srv, 0, 8), range(ResourceType::Uav, 16, 4)],
        io: StageIo::Cs(ComputeIo { rsrc2: 2 << 1, threads: [1, 1, 1] }),
        code: code.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("io");
    super::shader::RAW_VIEWS_HERE.set(Some(first));
    super::shader::VIEW_LIMIT_HERE.set(Some(heap_limit));
    let r = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    });
    super::shader::RAW_VIEWS_HERE.set(None);
    super::shader::VIEW_LIMIT_HERE.set(None);
    r.expect("translates")
}

/// vkback's host clamps view indices to the reserve slot past the title's views, not to the slot below
/// the raw twins (2^21 - 1: past the image family's array, 1 MiB past the descriptor buffer's end with
/// RDNA2's 64-byte image descriptors, GitHub issue 17).
#[test]
fn the_vkback_host_clamps_views_to_the_reserve_slot() {
    assert_eq!(lower::vkback_view_settings(), (super::VKBACK_RAW_VIEWS, super::VKBACK_HEAP_SLOTS));
    assert_eq!(super::VKBACK_HEAP_SLOTS, 1_245_184);
}

/// Heap index 2^21 - 1, picked as a raw buffer: the title index clamps to the reserve slot
/// (`VKBACK_HEAP_SLOTS`) before the twin base is ORed in, so the twin index is the buffer family's
/// last slot, `2^21 + VKBACK_HEAP_SLOTS` (the twin handles come bounded). Without twins the same
/// index, and the table's UAV, clamp to the reserve slot in the handle.
#[test]
fn index_2_pow_21_minus_1_becomes_the_reserve_slot() {
    let (first, limit) = (super::VKBACK_RAW_VIEWS, super::VKBACK_HEAP_SLOTS);
    let at = 32 * (first - 1);
    let twins = lower_picked_raw(first, limit, at);
    assert_eq!(twins.twin_limit, Some(limit), "the twin clamp is the reserve slot");
    assert_eq!(first | limit, first + limit, "the twin index is raw_views + the reserve slot");
    assert_ne!(first | limit, 2 * first - 1, "not the last slot below 2^22");
    assert!(twins.view_clamps.iter().all(Option::is_none), "twins and the count come bounded: {:?}", twins.view_clamps);
    let plain = lower_picked_raw(0, limit, at);
    assert_eq!(plain.twin_limit, None);
    let clamped = plain.view_clamps.iter().filter(|c| **c == Some(limit)).count();
    assert_eq!(clamped, 2, "the picked buffer and the table's UAV clamp to the reserve: {:?}", plain.view_clamps);
    assert!(plain.view_clamps.iter().all(|c| c.is_none() || *c == Some(limit)), "no other clamp: {:?}", plain.view_clamps);
}

/// A host with no view heap limit keeps the old bound for twins (the last slot below them) and clamps
/// no view.
#[test]
fn without_a_heap_limit_the_twin_clamp_is_the_last_slot_below_the_twins() {
    let first = 8;
    let lowered = lower_picked_raw(first, 0, 32 * 1000);
    assert_eq!(lowered.twin_limit, Some(first - 1));
    assert!(lowered.view_clamps.iter().all(Option::is_none));
    assert_eq!(lowered.views_counted, 0, "no limit, no count");
}

/// With the count on (`VICTORY_VIEW_PAST_COUNT=1`), a compute program counts the view indices
/// that reach the reserve slot, through a handle at the count's own slot (bounded: past the
/// reserve); one count for the program's one block.
#[test]
fn a_compute_program_counts_view_indices_past_the_heap() {
    let (first, limit) = (super::VKBACK_RAW_VIEWS, super::VKBACK_HEAP_SLOTS);
    super::shader::VIEW_PAST_COUNT_HERE.set(Some(true));
    let lowered = lower_picked_raw(first, limit, 32 * 7);
    super::shader::VIEW_PAST_COUNT_HERE.set(None);
    assert_eq!(lowered.views_counted, 1);
}

/// The count is off by default: a compute program with the heap limit set clamps its views and
/// emits no count.
#[test]
fn with_the_count_off_a_compute_program_counts_nothing() {
    let (first, limit) = (super::VKBACK_RAW_VIEWS, super::VKBACK_HEAP_SLOTS);
    super::shader::VIEW_PAST_COUNT_HERE.set(Some(false));
    let lowered = lower_picked_raw(first, limit, 32 * 7);
    super::shader::VIEW_PAST_COUNT_HERE.set(None);
    assert_eq!(lowered.views_counted, 0);
    let plain = lower_picked_raw(0, limit, 32 * 7);
    assert_eq!(plain.views_counted, 0, "the default (unset) is off");
    assert!(plain.view_clamps.contains(&Some(limit)), "the clamp stays: {:?}", plain.view_clamps);
}
