//! Depth twins (twin.rs) and the slots that name them, without the title: a real backend, a depth texture
//! with shader-written contents, and its values read back from the GPU after each step. Run with
//! `--ignored twin_ --test-threads=1`.

use super::*;
use crate::twin::PLANE_DEPTH;
use ash::vk;
use frame::d3d::ResourceDesc;
use frame::objects::{Object, ResourceInfo};
use frame::views::{VIEW_TAG, View};

const HEAP: u64 = 0x70_0000_0000;
const SIZE: u32 = 64;
const LIST: u64 = 0x6100_0000;
const QUEUE: u64 = 0x6200_0000;
/// A slot's words that are no view.
const EMPTY: [u32; 3] = [0; 3];

fn setup() -> Live {
    let mem = std::sync::Arc::new(umem::Memory::new(umem::Config { full_features: true, ..Default::default() }).expect("umem"));
    let dir = std::env::temp_dir().join("vkback-twinslots");
    let tools = crate::shader::Tools::live(None, dir.join("tr"), dir.join("none"), dir.join("none"), crate::shader::Host::probe().expect("host"));
    let cfg = crate::Config { tools, capture: dir, shaders: vec![], skip_upload: Default::default(), heap_slots: crate::layout::HEAP_SLOTS, heap_addrs: Default::default() };
    let dev = crate::dev::Dev::from_umem(mem.clone()).expect("dev");
    let be = crate::VulkanBackend::with_dev(cfg, dev, Some(crate::tmem::TitleMemory::new(mem))).expect("backend");
    let mut live = Live::new(be, Box::new(|_| {}));
    live.be.heaps.insert(1, crate::Heap { kind: 0, start: HEAP, count: 1024 });
    live.be.rebuild_view_heaps();
    live
}

struct Bench {
    live: Live,
    depth: u64,
    seq: u64,
    unordered: [u32; 3],
    shader: [u32; 3],
}

fn read(slot: u64, words: [u32; 3]) -> SlotRead {
    SlotRead { addr: HEAP + slot * 32, words }
}

impl Bench {
    /// A D16 texture the title made as an object, with an unordered and a shader view in the view table.
    fn new() -> Bench {
        let mut live = setup();
        let depth = 0x6000_0000;
        // D16_UNORM; depth target and unordered access.
        let desc = ResourceDesc { dimension: 3, alignment: 0, width: u64::from(SIZE), height: SIZE, depth_or_array: 1, mips: 1, format: 55, samples: 1, quality: 0, layout: 0, flags: 2 | 4 };
        let info = ResourceInfo { desc: Some(desc), address: None, size: 0, size_is_estimate: true, heap: None };
        live.objects.by_id.insert(depth, vec![Object { id: depth, kind: Kind::Resource(info), entry: None, created: 0, gone: None, in_window: false, addresses: vec![] }]);
        live.obj(depth, 1).expect("the texture is made");
        let mut view = |v: View| {
            live.table.entries.push((v, 1));
            [VIEW_TAG, live.table.entries.len() as u32 - 1, 1]
        };
        // R16_UNORM, Texture2D: level 0 (unordered); the default mapping, one level (shader).
        let unordered = view(View::Unordered { resource: depth, counter: 0, desc: Some([56, 4, 0, 0, 0, 0, 0, 0, 0, 0]) });
        let shader = view(View::Shader { resource: depth, desc: Some([56, 4, 0x1688, 0, 0, 1, 0, 0, 0, 0]) });
        let mut b = Bench { live, depth, seq: 2, unordered, shader };
        // The setup work runs, so slots of the new images are no longer held back (`hold_new`).
        b.execute(&[], |_| {});
        b.live.be.wait_gpu();
        b
    }

    /// One Execute as `Live::call_inner` runs it: the changed heap slots, then one list.
    fn execute(&mut self, changed: &[SlotRead], list: impl FnOnce(&mut Bench)) {
        self.seq += 1;
        self.live.be.index_slots_begin();
        self.live.slot_reads(changed, self.seq);
        let retry = self.live.retry_slot_reads();
        assert!(retry.is_empty(), "a slot is held back");
        self.live.be.index_slots_end();
        self.live.be.begin_list(LIST, 1, 0);
        list(self);
        self.live.be.end_list(LIST);
        self.live.be.submit(QUEUE, &[LIST]);
    }

    /// The title draws into the depth texture.
    fn drawn(&mut self, v: f32) {
        self.live.be.clear_dsv(TargetRef { handle: 0, resource: self.depth, desc: None, depth: true }, 1, v, 0, &[]);
    }

    /// An op of the list reads these table slots. `write`: what its shader stores through the unordered view.
    fn op(&mut self, slots: &[SlotRead], write: Option<f32>) {
        self.live.slot_reads(slots, self.seq);
        let be = &mut self.live.be;
        if let Some(v) = write {
            let cb = be.cb.expect("in a list");
            let twin = be.twins[&(self.depth, PLANE_DEPTH)].image;
            let all = vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1);
            be.barrier_all(cb);
            // SAFETY: the list's open command buffer; the twin is alive and in GENERAL.
            unsafe { be.vk.cmd_clear_color_image(cb, twin, vk::ImageLayout::GENERAL, &vk::ClearColorValue { float32: [v; 4] }, &[all]) };
            be.barrier_all(cb);
        }
        be.dispatches += 1;
    }

    /// The depth texture's value as an op recorded now sees it, copied out in list order.
    fn sample(&mut self, to: vk::Buffer) {
        let be = &mut self.live.be;
        let (cb, image) = (be.cb.expect("in a list"), be.images[&self.depth].image);
        be.barrier_all(cb);
        // SAFETY: the list's open command buffer; the image and the buffer outlive the batch.
        unsafe { be.vk.cmd_copy_image_to_buffer(cb, image, vk::ImageLayout::GENERAL, to, &[region()]) };
        be.barrier_all(cb);
    }

    /// How often the log's counter with this text was hit.
    fn noted(&self, text: &str) -> u64 {
        self.live.be.issues.iter().filter(|(k, _)| k.contains(text)).map(|(_, v)| v.n).sum()
    }

    fn host_buffer(&self) -> crate::dev::Buf {
        self.live.be.d.buffer(u64::from(SIZE * SIZE * 2), vk::BufferUsageFlags::TRANSFER_DST, true).expect("buffer")
    }

    /// The value all of the depth texture has once everything sent has run.
    fn depth_now(&mut self) -> f32 {
        let out = self.host_buffer();
        self.live.be.wait_gpu();
        let be = &self.live.be;
        let image = be.images[&self.depth].image;
        // SAFETY: nothing else runs (`wait_gpu`), and `one_shot` waits for the copy.
        be.d.one_shot(|cb| unsafe { be.d.dev.cmd_copy_image_to_buffer(cb, image, vk::ImageLayout::GENERAL, out.buf, &[region()]) }).expect("copy");
        value(&out)
    }
}

fn region() -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::DEPTH).layer_count(1))
        .image_extent(vk::Extent3D { width: SIZE, height: SIZE, depth: 1 })
}

fn value(b: &crate::dev::Buf) -> f32 {
    // SAFETY: a mapped buffer of SIZE * SIZE 16-bit values the GPU is done with.
    let v = unsafe { std::slice::from_raw_parts(b.ptr as *const u16, (SIZE * SIZE) as usize) };
    assert!(v.iter().all(|x| *x == v[0]), "one value all over");
    // To two places: 16 bits are finer.
    (f32::from(v[0]) / 65535.0 * 100.0).round() / 100.0
}

/// A shader's write goes into the depth texture, and a later drawn one is kept.
fn written_then_drawn() -> Bench {
    let mut b = Bench::new();
    let slot = read(5, b.unordered);
    b.execute(&[slot], |b| {
        b.drawn(0.25);
        b.op(&[slot], Some(0.5));
    });
    assert_eq!(b.depth_now(), 0.5, "the shader's write");
    b.execute(&[], |b| b.drawn(0.75));
    assert_eq!(b.depth_now(), 0.75, "the drawn value");
    b
}

/// The heap sync brings the twin's slot again, unchanged: no op reads it there, so the older twin must not
/// replace what was drawn since.
#[test]
#[ignore = "needs the GPU"]
fn twin_slot_brought_again_keeps_drawn_depth() {
    let mut b = written_then_drawn();
    let slot = read(5, b.unordered);
    b.execute(&[slot], |_| {});
    assert_eq!(b.depth_now(), 0.75);
    assert_eq!(b.noted("its slot among the heap's changes"), 1);
    std::mem::forget(b);
}

/// The title reuses the twin's slot for something else (its slots are a ring).
#[test]
#[ignore = "needs the GPU"]
fn twin_slot_reused_keeps_drawn_depth() {
    let mut b = written_then_drawn();
    b.execute(&[read(5, EMPTY)], |_| {});
    assert_eq!(b.depth_now(), 0.75);
    assert_eq!(b.noted("its slot among the heap's changes"), 1);
    std::mem::forget(b);
}

/// The first read of a twin's slot comes with the op itself, not with the heap sync before.
#[test]
#[ignore = "needs the GPU"]
fn twin_slot_first_read_by_a_list() {
    let mut b = Bench::new();
    let slot = read(6, b.unordered);
    b.execute(&[], |b| {
        b.drawn(0.25);
        b.op(&[slot], Some(0.5));
    });
    assert_eq!(b.depth_now(), 0.5);
    assert_eq!(b.noted("slot written at the op that uses it"), 1);
    std::mem::forget(b);
}

/// A list writes the depth texture in a shader and reads it in a later op.
#[test]
#[ignore = "needs the GPU"]
fn twin_write_seen_by_a_later_op_of_the_list() {
    let mut b = Bench::new();
    let (w, r) = (read(7, b.unordered), read(8, b.shader));
    let seen = b.host_buffer();
    b.execute(&[w, r], |b| {
        b.drawn(0.25);
        b.op(&[w], Some(0.5));
        b.op(&[r], None);
        b.sample(seen.buf);
    });
    assert_eq!(b.depth_now(), 0.5, "after the list");
    assert_eq!(value(&seen), 0.5, "in the list");
    assert_eq!(b.noted("read by an op after an earlier one"), 1);
    std::mem::forget(b);
}

/// One op with both views, in either order of its slots: what it writes is not lost.
#[test]
#[ignore = "needs the GPU"]
fn twin_write_kept_when_the_op_also_reads() {
    for both in [[0, 1], [1, 0]] {
        let mut b = Bench::new();
        let slots = [read(9, b.unordered), read(10, b.shader)];
        let seen = b.host_buffer();
        b.execute(&slots, |b| {
            b.drawn(0.25);
            b.op(&slots[..1], Some(0.5));
            let order = both.map(|i| slots[i]);
            b.live.slot_reads(&order, b.seq);
            b.sample(seen.buf);
            b.op(&order, Some(0.75));
        });
        assert_eq!(b.depth_now(), 0.75, "slots in the order {both:?}");
        assert_eq!(value(&seen), 0.5, "what the op reads, slots in the order {both:?}");
        std::mem::forget(b);
    }
}
