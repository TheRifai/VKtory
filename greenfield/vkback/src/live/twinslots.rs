//! Depth twins (twin.rs) and the slots that name them, without the title: a real backend, a depth texture
//! with shader-written contents, and its values read back from the GPU after each step. Run with
//! `--ignored twinslots --test-threads=1`. Also the setup flush in the middle of an open list
//! (`flush_serial_`, retire.rs).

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

/// A live backend on a umem device of its own, with no title (also flatviews.rs's zero-check test).
pub(crate) fn setup() -> Live {
    let mem = std::sync::Arc::new(umem::Memory::new(umem::Config { full_features: true, ..Default::default() }).expect("umem"));
    let dir = std::env::temp_dir().join("vkback-twinslots");
    let tools = crate::shader::Tools::live(None, dir.join("tr"), dir.join("none"), dir.join("none"), crate::shader::Host::probe().expect("host"));
    let cfg = crate::Config { tools, capture: dir, shaders: vec![], skip_upload: Default::default(), heap_slots: crate::layout::HEAP_SLOTS, heap_addrs: Default::default() };
    let dev = crate::dev::Dev::from_umem(mem.clone()).expect("dev");
    let be = crate::VulkanBackend::with_dev(cfg, dev, Some(crate::tmem::TitleMemory::new(mem))).expect("backend");
    let mut live = Live::new(be, Box::new(|_| {}));
    live.be.heaps.insert(1, crate::Heap { kind: 0, start: HEAP, count: 1024, made: 0, synced: true });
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

/// Whether a slot nulled by a supersede is written with its old words at the index slots, after `zeros` brought it empty.
fn written_after(traced: bool, zeros: impl FnOnce(&mut Bench, SlotRead)) -> bool {
    let mut b = Bench::new();
    let slot = read(9, b.shader);
    b.execute(&[slot], |_| {});
    b.live.be.superseded.push(slot.addr);
    b.execute(&[], |_| {});
    assert_eq!(b.live.slot_cache.get(slot.addr), EMPTY, "nulled");
    if traced {
        b.live.trace = Some(std::fs::File::create("/dev/null").expect("no trace kept"));
    }
    zeros(&mut b, read(9, EMPTY));
    b.execute(&[slot], |_| {});
    let written = b.live.slot_cache.get(slot.addr) == slot.words;
    std::mem::forget(b);
    written
}

/// Only the zeros an Execute brings say that the title emptied the slot (issue #128), with a frame trace open too.
#[test]
#[ignore = "needs the GPU"]
fn a_nulled_slot_is_written_again_once_the_title_emptied_it() {
    for traced in [false, true] {
        assert!(written_after(traced, |b, zeros| b.execute(&[zeros], |_| {})));
        assert!(!written_after(traced, |b, zeros| b.execute(&[], |b| b.op(&[zeros], None))));
        assert!(!written_after(traced, |b, zeros| {
            b.live.be.index_slots_begin();
            b.live.be.retry_pass(true);
            b.live.slot_reads(&[zeros], b.seq);
            b.live.be.retry_pass(false);
            b.live.be.index_slots_end();
        }));
    }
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

/// The Execute brought the twin's slot; the op's record of it is older (what was in the slot before). The op writes the
/// twin all the same: its read counts as one with the slot's words does.
#[test]
#[ignore = "needs the GPU"]
fn twin_slot_read_with_an_older_record_counts_as_read() {
    let state = |record: fn(&Bench) -> [u32; 3]| {
        let mut b = Bench::new();
        let (slot, old) = (read(6, b.unordered), read(6, record(&b)));
        b.execute(&[slot], |b| {
            b.drawn(0.25);
            b.op(&[old], Some(0.5));
        });
        assert_eq!(b.depth_now(), 0.5, "the shader's write");
        let t = &b.live.be.twins[&(b.depth, PLANE_DEPTH)];
        let state = (t.used, t.depth_newer, t.ever, t.twin_newer, t.newer_before);
        std::mem::forget(b);
        state
    };
    let same = state(|b| b.unordered);
    assert_eq!(state(|_| EMPTY), same);
    assert_eq!(state(|b| b.shader), same);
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

/// A small image and a buffer no recorded command names, let go by the open list as a retired image
/// and a list temporary are (`retire_image`, `inflight_temps`): tagged `serial + 1`. Their handles.
fn let_go(be: &mut crate::VulkanBackend) -> (vk::Image, vk::Buffer) {
    let fmt = vk::Format::R8G8B8A8_UNORM;
    let ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(fmt)
        .extent(vk::Extent3D { width: 4, height: 4, depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: a new image and memory of its own, bound once; nothing records a use of either.
    let (image, mem) = unsafe {
        let image = be.d.dev.create_image(&ci, None).expect("image");
        let mem = be.d.alloc(be.d.dev.get_image_memory_requirements(image), vk::MemoryPropertyFlags::DEVICE_LOCAL, false).expect("memory");
        be.d.dev.bind_image_memory(image, mem, 0).expect("bind");
        (image, mem)
    };
    // R8G8B8A8_UNORM, 4x4.
    let desc = ResourceDesc { dimension: 3, alignment: 0, width: 4, height: 4, depth_or_array: 1, mips: 1, format: 28, samples: 1, quality: 0, layout: 0, flags: 0 };
    be.retire_image(crate::Img { image, mem, desc, fmt, bpp: 4, layers: 1, mips: 1, depth: false, base: 0 }, vec![], "flush test image");
    let temp = be.d.buffer(256, vk::BufferUsageFlags::TRANSFER_DST, true).expect("buffer");
    let buf = temp.buf;
    be.inflight_temps.push((be.serial + 1, vec![temp]));
    (image, buf)
}

/// The tags of the image and buffer `let_go` made, while they wait to be freed.
fn tags(be: &crate::VulkanBackend, image: vk::Image, buf: vk::Buffer) -> (Option<u64>, Option<u64>) {
    let i = be.retired.iter().find(|r| r.2.as_ref().is_some_and(|m| m.image == image)).map(|r| r.0);
    let b = be.inflight_temps.iter().find(|t| t.1.iter().any(|x| x.buf == buf)).map(|t| t.0);
    (i, b)
}

/// The timeline's value: the serial the GPU has passed.
fn done(be: &crate::VulkanBackend) -> u64 {
    // SAFETY: the backend's own timeline semaphore.
    unsafe { be.d.dev.get_semaphore_counter_value(be.timeline) }.expect("timeline")
}

/// The setup flush in the middle of an open list (F1, retire.rs) on the real path: the list lets go of
/// an image and a temporary (`let_go`, tag S+1), then an op first reads a depth twin's slot, so the twin
/// gets memory of its own; its wait (`own_memory` -> `wait_fresh`) records and flushes setup work, which
/// takes serial S+1 (`bump_serial` -> `move_list_tags`), waits for it and retires, all before the list
/// is submitted. `moving`: as built (the tags move to S+2). `check` runs right after the op, the list
/// still open, with the handles and S. Returns the bench and the handles.
fn flush_in_a_list(moving: bool, check: impl FnOnce(&mut Bench, vk::Image, vk::Buffer, u64)) -> (Bench, vk::Image, vk::Buffer) {
    let mut b = Bench::new();
    b.live.be.open.no_move = !moving;
    let slot = read(11, b.unordered);
    let mut out = None;
    b.execute(&[], |b| {
        b.drawn(0.25);
        assert!(!b.live.be.twins.contains_key(&(b.depth, PLANE_DEPTH)), "no twin before the op");
        let s = b.live.be.serial;
        let (image, buf) = let_go(&mut b.live.be);
        assert_eq!(tags(&b.live.be, image, buf), (Some(s + 1), Some(s + 1)));
        b.op(&[slot], Some(0.5));
        assert!(b.live.be.twins.contains_key(&(b.depth, PLANE_DEPTH)), "the op made the twin");
        assert!(b.live.be.open.is_open(), "the list is still open");
        assert!(b.live.be.open.flushes >= 1, "a setup flush inside the list");
        assert!(done(&b.live.be) > s, "the GPU passed the old tag S+1 before the list went out");
        check(b, image, buf, s);
        out = Some((image, buf));
    });
    let (image, buf) = out.expect("the list ran");
    (b, image, buf)
}

/// The fix: what the open list let go outlives the setup batch flushed in its middle and goes once the
/// list's own batch is done; nothing is counted as freed early.
#[test]
#[ignore = "needs the GPU"]
fn flush_serial_keeps_what_an_open_list_let_go() {
    let (mut b, image, buf) = flush_in_a_list(true, |b, image, buf, s| {
        let be = &b.live.be;
        assert!(be.open.moved >= 2, "the image's and the temporary's tags moved: {}", be.open.moved);
        assert_eq!(be.open.early, 0, "nothing the list names freed early");
        let (i, t) = tags(be, image, buf);
        assert!(i.is_some_and(|t| t > s + 1), "the image waits for the list's serial: {i:?}");
        assert!(t.is_some_and(|t| t > s + 1), "the temporary waits for the list's serial: {t:?}");
    });
    assert_eq!(b.depth_now(), 0.5, "the op's write through the twin");
    b.live.be.wait_gpu();
    assert_eq!(tags(&b.live.be, image, buf), (None, None), "both freed after the list's batch");
    assert_eq!(b.live.be.open.early, 0);
    std::mem::forget(b);
}

/// The bug, to show the check sees it: with the move off, the image the open list let go is freed as
/// soon as the setup batch is done, before the list is submitted, and `early` counts it. Safe only
/// because no recorded command names that image (`let_go`). The temporary is freed too but not
/// counted: by its tag it cannot be told from the setup batch's own temporaries.
#[test]
#[ignore = "needs the GPU"]
fn flush_serial_unmoved_tags_are_counted_early() {
    let (mut b, _, _) = flush_in_a_list(false, |b, image, buf, _| {
        let be = &b.live.be;
        assert_eq!(be.open.moved, 0, "the move is off");
        assert!(be.open.early >= 1, "the image's early free is counted: {}", be.open.early);
        assert_eq!(tags(be, image, buf), (None, None), "both freed while the list was open");
    });
    b.live.be.wait_gpu();
    std::mem::forget(b);
}
