//! Always-bound title windows (`UMEM_SPARSE_DUMMY=1`, umem dummy.rs): the production `window()` with
//! capture replay, the external handle type and SPARSE_ALIASED; holes that read the zero dummy; unbinds
//! that leave as dummy pieces. Tests 1, 2, 4 and 5 of reviews/fable-residency-plan-20261204.md. They run
//! in both arms (the suite runs once with `UMEM_SPARSE_DUMMY=0` too); what only the new arm does is
//! asserted where `zero_dummy()` is Some.
//!
//! GPU reads here are vkCmdCopyBuffer only (vector memory). The scalar-load proof is vkback's
//! `tests/scalar_hole_read.rs`. Never write the negative control (no residency flag and no dummy): a
//! scalar load from a page left on PRT hangs the GPU.
mod common;
use ash::vk;
use common::*;
use umem::*;

/// A title address below the title window's end (2^37) with `len` bytes free for a reservation, so the
/// title window (window 0) shows it at offset = address, mapped or not.
fn title_range(len: u64) -> usize {
    (0x18_0000_0000usize..1 << TITLE_ADDRESS_BITS).step_by(0x1000_0000).find_map(|a| reserve(Some(a), len).ok()).expect("a free title range")
}

/// A committed scratch range to copy window bytes into, read by the CPU.
struct Scratch { at: usize, block: Block }

impl Scratch {
    fn new(h: &Harness) -> Scratch {
        let at = title_range(4 * MIB);
        Scratch { at, block: h.mem.commit(Kind::GttCached, at, 4 * MIB).unwrap() }
    }

    /// `len` bytes of the title window at `offset` (a title address: mapped or a hole), through a GPU copy.
    fn read(&self, h: &Harness, offset: u64, len: u64) -> Vec<u32> {
        let (win, _) = h.mem.title_window().expect("title window");
        unsafe { for i in 0..(len / 4) as usize { wr(self.at + i * 4, 0x5eed_5eed); } }
        let (db, d_o, _) = h.mem.gpu_address_of(self.at).unwrap();
        h.gpu(|d, cb| unsafe { d.cmd_copy_buffer(cb, win, db, &[vk::BufferCopy { src_offset: offset, dst_offset: d_o, size: len }]) });
        unsafe { (0..(len / 4) as usize).map(|i| rd(self.at + i * 4)).collect() }
    }

    fn zeros(&self, h: &Harness, offset: u64, len: u64) -> bool {
        self.read(h, offset, len).iter().all(|&v| v == 0)
    }

    fn done(self, h: &Harness) {
        h.mem.decommit(&self.block).unwrap();
    }
}

/// Test 1: the title window is at exactly `BIAS_REQUEST` (no PRT bit ORed in), made by the production
/// `window()` (capture replay, the external handle type, SPARSE_ALIASED); a second window gives the same bias.
#[test]
fn an_always_bound_window_is_where_it_was_asked_to_be() {
    let h = harness(small_cfg());
    let (_, da) = h.mem.title_window().expect("title window");
    if h.mem.zero_dummy().is_some() {
        assert_eq!(da, BIAS_REQUEST, "the title window's device address");
    }
    assert_eq!(h.mem.device_bias(), da);
    // Window 1 (title addresses from 2^37): declared as ours, so it is no rule-32 mapping.
    let w = (0x20_0000_0000usize..0x40_0000_0000).step_by(0x1000_0000).find_map(|a| reserve(Some(a), 64 * MIB).ok()).expect("a free range in window 1");
    h.mem.host_range(w, 64 * MIB);
    let b = h.mem.commit(Kind::GttCached, w, MIB).unwrap();
    assert_eq!(h.mem.device_bias(), da, "the second window has the same bias");
    assert_eq!(h.mem.gpu_address_of(w).unwrap().2, da + w as u64);
    unsafe { wr(w + 64, 0x1234_5678) };
    h.copy(w, w + 4096, 4096);
    unsafe { assert_eq!(rd(w + 4096 + 64), 0x1234_5678, "the second window reads and writes") };
    h.mem.decommit(&b).unwrap();
}

/// Test 2: pages never bound read zeros through vkCmdCopyBuffer: at offset 0, across a 32 MiB boundary,
/// and at the window's last page.
#[test]
fn pages_never_bound_read_zeros() {
    let h = harness(small_cfg());
    let s = Scratch::new(&h);
    let last = (1u64 << TITLE_ADDRESS_BITS) - 4096;
    for (at, len) in [(0, 4096), (7 * DUMMY_SIZE - 8192, 16384), (last, 4096)] {
        let got = s.read(&h, at, len);
        assert!(got.iter().all(|&v| v == 0), "{at:#x}+{len:#x}: a page never bound reads {:#x?}", got.iter().find(|&&v| v != 0));
    }
    s.done(&h);
}

/// Test 4: an unview across a 32 MiB boundary: both sides read zero afterwards, and its one unbind
/// leaves as two dummy pieces (one null unbind in the residency arm). Adjacent unviews inside one
/// 32 MiB block merge into one piece.
#[test]
fn an_unview_across_a_32_mib_boundary_reads_zero_on_both_sides() {
    let h = harness(small_cfg());
    let w = title_range(128 * MIB);
    assert!((w as u64).is_multiple_of(DUMMY_SIZE));
    let pool = h.mem.create_pool(Kind::GttCached, 16 * MIB, 4 * MIB).unwrap();
    let s = Scratch::new(&h);
    let edge = w + DUMMY_SIZE as usize; // a 32 MiB boundary of the window
    // One view of 128 KiB across the boundary (one mapping: one bind, one unbind).
    let v = edge - 64 * KIB as usize;
    h.mem.pool_view(pool, 0, 128 * KIB, v).unwrap();
    unsafe { wr(v + 8, 0xA1); wr(edge + 8, 0xB2); }
    let got = s.read(&h, v as u64, 128 * KIB);
    assert_eq!((got[2], got[16 * 1024 + 2]), (0xA1, 0xB2), "the view reads its pages");
    let s0 = h.mem.stats();
    h.mem.unview(v, 128 * KIB).unwrap();
    assert!(s.zeros(&h, v as u64, 128 * KIB), "both sides of the boundary read zero");
    let s1 = h.mem.stats();
    let dummy = h.mem.zero_dummy().is_some();
    assert_eq!(s1.binds_queued - s0.binds_queued, 1, "one unbind queued");
    assert_eq!(s1.binds_sent - s0.binds_sent, if dummy { 2 } else { 1 }, "sent: one dummy piece per 32 MiB block");
    // Adjacent unviews inside one block: one piece.
    for i in 0..4u64 { h.mem.pool_view(pool, i * 64 * KIB, 64 * KIB, w + (i * 64 * KIB) as usize).unwrap(); }
    h.fill(w, 256 * KIB, 0x77);
    let s2 = h.mem.stats();
    for i in 0..4u64 { h.mem.unview(w + (i * 64 * KIB) as usize, 64 * KIB).unwrap(); }
    assert!(s.zeros(&h, w as u64, 256 * KIB), "the merged hole reads zero");
    let s3 = h.mem.stats();
    assert_eq!(s3.binds_queued - s2.binds_queued, 4);
    assert_eq!(s3.binds_sent - s2.binds_sent, 1, "four adjacent unviews in one block merge into one");
    s.done(&h);
    h.mem.destroy_pool(pool).unwrap();
}

/// Test 5: a bind and an unview of the same range in one flush (coalesced: the unbind replaces the bind)
/// leaves a hole; an unview then a bind leaves the bind. The GPU reads the final state.
#[test]
fn bind_and_unview_in_one_flush_leave_the_last_state() {
    let h = harness(small_cfg());
    let w = title_range(64 * MIB);
    let pool = h.mem.create_pool(Kind::GttCached, 16 * MIB, 4 * MIB).unwrap();
    let src = w + 16 * MIB as usize;
    let s = Scratch::new(&h);
    h.mem.pool_view(pool, 4 * MIB, 64 * KIB, src).unwrap();
    h.fill(src, 64 * KIB, 0xC0C0);
    // Bound, then unviewed, no reader in between: one flush, the unbind wins.
    let before = h.mem.stats().bind_flushes;
    h.mem.pool_view(pool, 4 * MIB, 64 * KIB, w).unwrap();
    h.mem.unview(w, 64 * KIB).unwrap();
    assert!(s.zeros(&h, w as u64, 64 * KIB), "bind then unview: a hole");
    assert!(h.mem.stats().bind_flushes - before <= 1, "coalesced into one flush");
    // Bound, unviewed and bound again in one flush: the page.
    h.mem.pool_view(pool, 4 * MIB, 64 * KIB, w).unwrap();
    h.mem.unview(w, 64 * KIB).unwrap();
    h.mem.pool_view(pool, 4 * MIB, 64 * KIB, w).unwrap();
    assert!(s.read(&h, w as u64, 64 * KIB).iter().all(|&v| v == 0xC0C0), "unview then bind: the page");
    h.mem.unview(w, 64 * KIB).unwrap();
    h.mem.unview(src, 64 * KIB).unwrap();
    s.done(&h);
    h.mem.destroy_pool(pool).unwrap();
}
