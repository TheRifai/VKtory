//! No-device tests of the staged descriptor copies (the ruling's unit tests).

use super::*;
use crate::descjob::{PENDING, SlotMasks};
use std::cell::RefCell;

fn geo(boff: [u64; 2], dsz: [u64; 2]) -> Geo {
    Geo { boff, dsz, cnt: [1000, RAW_TWIN + 1000] }
}

fn rec(sel: u8, off: u64, fill: u8, len: usize) -> Rec {
    Rec::new(sel, off, &vec![fill; len]).expect("valid record")
}

#[test]
fn route_stages_only_fresh_stageable_in_mode_1() {
    assert_eq!(route(0, false, true), Route::Write);
    assert_eq!(route(0, true, true), Route::Hold);
    assert_eq!(route(0, true, false), Route::Hold);
    assert_eq!(route(1, false, true), Route::Write);
    assert_eq!(route(1, true, true), Route::Stage);
    assert_eq!(route(1, true, false), Route::Hold);
}

#[test]
fn stageable_needs_primary_heap_below_twin_and_live_direct_batched() {
    let heap = (0x1000, 0x2000);
    assert!(stageable(0x1000, heap, 5, true));
    assert!(!stageable(0x1000, heap, 5, false));
    assert!(!stageable(0x0fff, heap, 5, true));
    assert!(!stageable(0x2000, heap, 5, true));
    assert!(!stageable(0x1800, heap, RAW_TWIN, true));
}

#[test]
fn rec_rejects_unaligned_or_empty_or_long() {
    assert!(Rec::new(0, 2, &[0; 4]).is_err());
    assert!(Rec::new(0, 4, &[0; 6]).is_err());
    assert!(Rec::new(0, 4, &[]).is_err());
    assert!(Rec::new(0, 4, &[0; DESC_MAX + 4]).is_err());
    assert!(Rec::new(2, 8, &[0; 8]).is_ok());
}

#[test]
fn merge_joins_neighbours_and_keeps_buffers_apart() {
    let runs = merge(&[rec(0, 32, 2, 32), rec(0, 0, 1, 32), rec(2, 0, 3, 4), rec(0, 96, 4, 32)]);
    assert_eq!(runs.len(), 3);
    assert_eq!((runs[0].sel, runs[0].off, runs[0].bytes.len()), (0, 0, 64));
    assert_eq!(&runs[0].bytes[..32], &[1; 32]);
    assert_eq!(&runs[0].bytes[32..], &[2; 32]);
    assert_eq!((runs[1].sel, runs[1].off, runs[1].bytes.len()), (0, 96, 32));
    assert_eq!((runs[2].sel, runs[2].off, runs[2].bytes.len()), (2, 0, 4));
}

#[test]
fn merge_x_y_x_last_record_wins() {
    // X, then Y over it, then X again at the same bytes: the last (X) wins, one run.
    let runs = merge(&[rec(0, 64, 0xa, 32), rec(0, 64, 0xb, 32), rec(0, 64, 0xa, 32)]);
    assert_eq!(runs, vec![Run { sel: 0, off: 64, bytes: vec![0xa; 32] }]);
    // Partly overlapping: the later record's words win, the rest stay.
    let runs = merge(&[rec(0, 0, 1, 32), rec(0, 16, 2, 32)]);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].bytes.len(), 48);
    assert_eq!(&runs[0].bytes[..16], &[1; 16]);
    assert_eq!(&runs[0].bytes[16..], &[2; 32]);
}

#[test]
fn merge_cuts_runs_at_max_update_on_four_bytes() {
    let recs: Vec<Rec> = (0..(MAX_UPDATE / 64 + 10)).map(|i| rec(0, 64 * i as u64, i as u8, 64)).collect();
    let runs = merge(&recs);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].bytes.len(), MAX_UPDATE);
    assert_eq!(runs[1].off, MAX_UPDATE as u64);
    assert_eq!(runs[1].bytes.len(), 640);
    for r in &runs {
        assert!(r.off.is_multiple_of(4) && r.bytes.len().is_multiple_of(4) && r.bytes.len() <= MAX_UPDATE);
    }
    // The same with an overlap (the word-level path).
    let mut recs = recs;
    recs.push(rec(0, 0, 0xee, 64));
    let runs = merge(&recs);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].bytes.len(), MAX_UPDATE);
    assert_eq!(&runs[0].bytes[..64], &[0xee; 64]);
}

#[test]
fn slot_of_both_orders_padding_twin_and_stride_halves() {
    // Binding 0 first, padding between.
    let g = geo([0, 64 * 1000 + 128], [64, 32]);
    assert_eq!(slot_of(&g, 0, 0), Some(0));
    assert_eq!(slot_of(&g, 0, 64 * 7 + 60), Some(7));
    assert_eq!(slot_of(&g, 0, 64 * 1000 + 4), None, "padding");
    let b1 = 64 * 1000 + 128;
    assert_eq!(slot_of(&g, 0, b1 + 32 * 9), Some(9));
    assert_eq!(slot_of(&g, 0, b1 + 32 * u64::from(RAW_TWIN + 9)), Some(9), "raw twin");
    assert_eq!(slot_of(&g, 0, b1 + 32 * u64::from(RAW_TWIN + 1000)), None, "past the end");
    // Binding 1 first.
    let g = geo([32 * u64::from(RAW_TWIN + 1000), 0], [64, 32]);
    assert_eq!(slot_of(&g, 0, 32 * 3), Some(3));
    assert_eq!(slot_of(&g, 0, g.boff[0] + 64 * 3 + 8), Some(3));
    // Stride table: entries by 4 bytes, view addresses by 8.
    assert_eq!(slot_of(&g, 2, 4 * 11), Some(11));
    assert_eq!(slot_of(&g, 2, VIEW_ADDRESSES + 8 * 11), Some(11));
    assert_eq!(slot_of(&g, 2, VIEW_ADDRESSES + 8 * 11 + 4), Some(11));
    assert_eq!(slot_of(&g, 2, SLOT_STRIDES_BYTES), None);
    // Samplers are never a slot here.
    assert_eq!(slot_of(&g, 1, 0), None);
}

#[test]
fn pending_bit_survives_take_and_clear() {
    let mut m = SlotMasks::default();
    m.mark(5, 0b011);
    m.set_pending(5);
    assert!(m.pending(5));
    assert_eq!(m.get(5), 0b011, "get hands out bits 0-2 only");
    assert_eq!(m.take(5), 0b011, "take hands out bits 0-2 only");
    assert!(m.pending(5), "take keeps the pending bit");
    m.mark(5, 0b100);
    m.clear(5);
    assert_eq!(m.get(5), 0);
    assert!(m.pending(5), "clear keeps the pending bit");
    m.clear_pending(5);
    assert!(!m.pending(5));
    assert_eq!(PENDING & 0b111, 0);
}

#[test]
fn raw_twin_is_never_pending() {
    let mut m = SlotMasks::default();
    m.set_pending(RAW_TWIN);
    m.set_pending(RAW_TWIN + 3);
    assert!(!m.pending(RAW_TWIN));
    assert!(!m.pending(RAW_TWIN + 3));
    // A raw twin position maps to its slot, whose bit is the one that counts.
    assert_eq!(SlotMasks::slot_of_desc(1, RAW_TWIN + 3), Some(3));
    m.set_pending(3);
    assert!(m.pending(3));
}

#[test]
fn guard_cases() {
    let g = geo([0, 64 * 1000], [64, 32]);
    let mut m = SlotMasks::default();
    m.set_pending(7);
    // G-1: an image descriptor at binding 0 of a pending slot.
    assert_eq!(guard(1, &m, &g, 0, 64 * 7), Guard::Stage(7));
    // G-2: binding 1 and the raw twin of a pending slot.
    assert_eq!(guard(1, &m, &g, 0, 64 * 1000 + 32 * 7), Guard::Stage(7));
    assert_eq!(guard(1, &m, &g, 0, 64 * 1000 + 32 * u64::from(RAW_TWIN + 7)), Guard::Stage(7));
    // G-3: both stride halves.
    assert_eq!(guard(1, &m, &g, 2, 4 * 7), Guard::Stage(7));
    assert_eq!(guard(1, &m, &g, 2, VIEW_ADDRESSES + 8 * 7), Guard::Stage(7));
    // G-4: a neighbour passes.
    assert_eq!(guard(1, &m, &g, 0, 64 * 8), Guard::Pass);
    assert_eq!(guard(1, &m, &g, 2, 4 * 8), Guard::Pass);
    // G-5: samplers and mode 0 always pass.
    assert_eq!(guard(1, &m, &g, 1, 0), Guard::Pass);
    assert_eq!(guard(0, &m, &g, 0, 64 * 7), Guard::Pass);
    // An offset of no slot is reported.
    assert_eq!(guard(1, &m, &g, 2, SLOT_STRIDES_BYTES + 4), Guard::NoSlot);
    // After a null job's take/clear the slot is still guarded.
    m.mark(7, 0b111);
    let _ = m.take(7);
    m.clear(7);
    assert_eq!(guard(1, &m, &g, 0, 64 * 7), Guard::Stage(7));
}

#[test]
fn stage_carrier_pending_and_retire() {
    let mut s = Stage::default();
    assert!(s.take().is_none());
    s.push(11, rec(0, 0, 1, 32)).unwrap();
    s.pend(3, 11);
    assert!(s.push(12, rec(0, 64, 1, 32)).is_err(), "records outliving their carrier are an error");
    s.push(11, rec(2, 12, 1, 4)).unwrap();
    s.pend(3, 11);
    let (carrier, runs, n) = s.take().unwrap();
    assert_eq!((carrier, runs.len(), n), (11, 2, 2));
    assert!(s.recs_empty());
    // Restaged later: the later carrier moves it; the old carrier's retire leaves it pending.
    s.push(14, rec(0, 0, 2, 32)).unwrap();
    s.pend(3, 14);
    s.pend(4, 14);
    assert_eq!(s.retire(11, 14), Vec::<u32>::new());
    assert!(s.pending.get(&3) == Some(&14));
    let mut out = s.retire(14, 17);
    out.sort_unstable();
    assert_eq!(out, vec![3, 4]);
    assert!(!s.any());
    assert_eq!(s.n.longest, 4);
    assert_eq!(s.n.carriers, 1);
    // Device lost: everything goes.
    s.pend(9, 20);
    assert_eq!(s.clear(), vec![9]);
    assert!(!s.any() && s.recs_empty());
}

#[test]
fn raise_to_moves_the_reset_tags_to_the_carrier() {
    // Reset at serial 9 (tag 10); a flush with no lists open came between, the carrier is 11.
    let mut tags = [10u64, 10, 9, 11];
    assert_eq!(raise_to(Some((5, 10)), 5, 11, tags.iter_mut()), Some(2));
    assert_eq!(tags, [11, 11, 9, 11]);
    // The reset's tag is the carrier already: nothing raised.
    let mut tags = [11u64];
    assert_eq!(raise_to(Some((5, 11)), 5, 11, tags.iter_mut()), None);
    // Another slot's reset, or none: nothing raised.
    assert_eq!(raise_to(Some((6, 10)), 5, 11, tags.iter_mut()), None);
    assert_eq!(raise_to(None, 5, 11, tags.iter_mut()), None);
    // move_list_tags already moved them (a flush while lists were open): the stale tag is gone.
    let mut tags = [11u64, 11];
    assert_eq!(raise_to(Some((5, 10)), 5, 11, tags.iter_mut()), Some(0));
}

#[derive(Default)]
struct Log(RefCell<Vec<String>>);

impl Cmds for Log {
    unsafe fn update(&self, _cb: vk::CommandBuffer, buf: vk::Buffer, off: u64, data: &[u8]) {
        self.0.borrow_mut().push(format!("update {} +{off} {}", vk::Handle::as_raw(buf), data.len()));
    }
    unsafe fn barrier2(&self, _cb: vk::CommandBuffer, di: &vk::DependencyInfo<'_>) {
        // SAFETY: the pointer and count come from a live slice in `barrier`.
        let m = unsafe { std::slice::from_raw_parts(di.p_memory_barriers, di.memory_barrier_count as usize) };
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].src_access_mask, vk::AccessFlags2::TRANSFER_WRITE);
        assert!(m[0].dst_access_mask.contains(vk::AccessFlags2::DESCRIPTOR_BUFFER_READ_EXT));
        assert!(m[0].dst_access_mask.contains(vk::AccessFlags2::SHADER_STORAGE_READ));
        assert!(!m[0].dst_access_mask.contains(vk::AccessFlags2::HOST_READ));
        self.0.borrow_mut().push("barrier".into());
    }
}

#[test]
fn emit_records_every_run_then_the_barrier() {
    let log = Log::default();
    let bufs = [vk::Handle::from_raw(1), vk::Handle::from_raw(2), vk::Handle::from_raw(3)];
    let runs = merge(&[rec(2, 4, 1, 4), rec(0, 0, 1, 32)]);
    let cb = vk::CommandBuffer::null();
    // SAFETY: the log records the calls only.
    let n = unsafe { emit(&log, cb, bufs, &runs) };
    // SAFETY: as above.
    unsafe { barrier(&log, cb) };
    assert_eq!(n, 2);
    assert_eq!(*log.0.borrow(), vec!["update 1 +0 32".to_string(), "update 3 +4 4".into(), "barrier".into()]);
}

#[test]
fn report_names_every_count() {
    let mut s = Stage::default();
    s.n.hold = [3, 2, 1];
    s.n.guard = [1, 1, 1, 1];
    let r = s.report(0);
    assert!(r.starts_with("desc-ordered (VKB_DESC_ORDERED=0): would stage 10 = hold case 6 (arena 3 / own memory 2 / linear in place 1;"), "{r}");
    assert!(s.report(1).contains("): staged 10 = "));
    assert!(r.contains("+ guard 4 (image 1 / null 1 / bytes 1 / buffer view 1;"));
}
