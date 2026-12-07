//! Device tests of the staged descriptor copies (the ruling's D-1, D-2 and the large-run case).
//! Not run by `cargo test`: `cargo test -p vkback --lib descstage::gpu_tests -- --ignored
//! --test-threads=1`, through the GPU lock (`tools/lock.sh gpu`). They call the production
//! `emit` and `barrier` (through the tape, as `take_setup` does), `Stage`, `merge` and `guard`.
//!
//! - D-1: batch K reads slot 3 by index in a shader while it is blocked on a timeline wait the host
//!   signals later. Direct arm (negative control): the CPU writes image N's descriptor into the slot
//!   before K runs; K reads N, still in the undefined layout and unfilled (its memory holds poison),
//!   instead of A. Never run under the validation layers (it is invalid on purpose). Staged arm:
//!   the carrier (opening barrier, N's layout change, N's fill, the updates and their barrier, the
//!   closing barrier, then the list that asked) makes K read A and the list read N filled. Three
//!   forms: K and the carrier in separate submissions; in one vkQueueSubmit2; the fill and the
//!   updates in a second, taped command buffer (the shape `take_setup` has with a taped fill). Plus
//!   the carrier with nothing before it, and a merged run of at least 8 KB beside one 32 B record
//!   (the driver's two update paths).
//! - D-2: CPU writes of neighbours inside the same 64 B line as a staged slot, in a resource buffer
//!   (32 B apart) and a stride table (4 B apart), land while the carrier waits; the updates keep
//!   them. A later write of the staged slot itself is lost without the guard (the trap) and kept
//!   with it (staged behind, the last record winning).

use super::*;
use crate::dev::{Buf, Dev};
use crate::descjob::SlotMasks;

const A: u32 = 0xa11a_a11a;
const B: u32 = 0x0b0b_b0b0;
const POISON: u32 = 0xdead_beef;
const SLOT: u32 = 3;

struct Img {
    image: vk::Image,
    view: vk::ImageView,
}

struct H {
    d: Dev,
    tape: crate::tape::Tape,
    dbx: ash::ext::descriptor_buffer::Device,
    layout: vk::PipelineLayout,
    pipe: vk::Pipeline,
    /// The descriptor buffer (host-visible VRAM, as `dbuf0`), its binding-0 offset and descriptor size.
    db: Buf,
    boff: u64,
    dsz: usize,
    a: Img,
    /// The timeline the tape's workers retire by, and its next value.
    tl: vk::Semaphore,
    serial: u64,
}

fn mem_type(d: &Dev, bits: u32, want: vk::MemoryPropertyFlags) -> u32 {
    (0..d.mem.memory_type_count).find(|&i| bits & (1 << i) != 0 && d.mem.memory_types[i as usize].property_flags.contains(want)).expect("memory type")
}

fn timeline(d: &Dev) -> vk::Semaphore {
    let mut t = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE).initial_value(0);
    // SAFETY: a plain timeline semaphore on the test's device.
    unsafe { d.dev.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut t), None) }.expect("timeline")
}

impl H {
    fn new() -> H {
        let d = Dev::new().expect("device");
        let dbx = ash::ext::descriptor_buffer::Device::new(&d.instance, &d.dev);
        let fns = crate::tape::Fns { dev: d.dev.clone(), m5: d.m5.clone(), mesh: ash::ext::mesh_shader::Device::new(&d.instance, &d.dev), dbx: dbx.clone() };
        let tape = crate::tape::Tape::new(fns, d.pool, d.family);
        // SAFETY: test setup on the test's own device; every handle is used on it only.
        unsafe {
            let fp = d.instance.get_physical_device_format_properties(d.phys, vk::Format::R32_UINT);
            assert!(fp.linear_tiling_features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE | vk::FormatFeatureFlags::TRANSFER_DST), "linear R32_UINT storage images");
            let mut dbp = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
            d.instance.get_physical_device_properties2(d.phys, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut dbp));
            let dsz = dbp.storage_image_descriptor_size;
            assert!(dsz.is_multiple_of(4) && dsz <= DESC_MAX, "storage image descriptor of {dsz} bytes");
            let b = [vk::DescriptorSetLayoutBinding::default().binding(0).descriptor_type(vk::DescriptorType::STORAGE_IMAGE).descriptor_count(8).stage_flags(vk::ShaderStageFlags::COMPUTE)];
            let sl = d.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().flags(vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT).bindings(&b), None).unwrap();
            let boff = dbx.get_descriptor_set_layout_binding_offset(sl, 0);
            let size = dbx.get_descriptor_set_layout_size(sl);
            let pr = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(16)];
            let sls = [sl];
            let layout = d.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sls).push_constant_ranges(&pr), None).unwrap();
            let code: Vec<u32> = include_bytes!(concat!(env!("OUT_DIR"), "/slotread.spv")).chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
            let m = d.dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).unwrap();
            let ci = vk::ComputePipelineCreateInfo::default().flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT).stage(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(c"main")).layout(layout);
            let pipe = d.dev.create_compute_pipelines(vk::PipelineCache::null(), &[ci], None).unwrap()[0];
            let u = vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT | vk::BufferUsageFlags::TRANSFER_DST;
            let db = d.buffer_bar(size.max(1024), u).expect("descriptor buffer in host-visible VRAM");
            let tl = timeline(&d);
            let mut h = H { a: Img { image: vk::Image::null(), view: vk::ImageView::null() }, d, tape, dbx, layout, pipe, db, boff, dsz, tl, serial: 0 };
            h.a = h.image();
            let ai = h.a.image;
            h.d.one_shot(|cb| {
                h.d.dev.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().image_memory_barriers(&[to_general(ai)]));
                let c = vk::ClearColorValue { uint32: [A, 0, 0, 0] };
                h.d.dev.cmd_clear_color_image(cb, ai, vk::ImageLayout::GENERAL, &c, &[range()]);
            })
            .unwrap();
            h
        }
    }

    /// A 1x1 linear R32_UINT storage image in host-visible memory filled with `POISON`, left in
    /// the undefined layout.
    fn image(&self) -> Img {
        let d = &self.d;
        // SAFETY: the test's device; the memory is mapped only to write the poison, before binding.
        unsafe {
            let ci = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk::Format::R32_UINT)
                .extent(vk::Extent3D { width: 1, height: 1, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::LINEAR)
                .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let image = d.dev.create_image(&ci, None).unwrap();
            let req = d.dev.get_image_memory_requirements(image);
            let ty = mem_type(d, req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT);
            let mem = d.dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None).unwrap();
            let p = d.dev.map_memory(mem, 0, req.size, vk::MemoryMapFlags::empty()).unwrap().cast::<u32>();
            for i in 0..(req.size / 4) as usize {
                p.add(i).write(POISON);
            }
            d.dev.unmap_memory(mem);
            d.dev.bind_image_memory(image, mem, 0).unwrap();
            let vi = vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(vk::Format::R32_UINT).subresource_range(range());
            let view = d.dev.create_image_view(&vi, None).unwrap();
            Img { image, view }
        }
    }

    /// The storage-image descriptor of `view` (GENERAL layout), as `img_blob` makes it.
    fn blob(&self, view: vk::ImageView) -> Vec<u8> {
        let info = vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL);
        let g = vk::DescriptorGetInfoEXT::default().ty(vk::DescriptorType::STORAGE_IMAGE).data(vk::DescriptorDataEXT { p_storage_image: &info });
        let mut out = vec![0u8; self.dsz];
        // SAFETY: a valid view of the test's device; `out` has the descriptor's size.
        unsafe { self.dbx.get_descriptor(&g, &mut out) };
        out
    }

    fn slot_off(&self, slot: u32) -> u64 {
        self.boff + u64::from(slot) * self.dsz as u64
    }

    /// Every slot shows A (the CPU write of today's direct descriptors).
    fn reset_slots(&self) {
        let a = self.blob(self.a.view);
        for s in 0..8 {
            // SAFETY: inside the mapped descriptor buffer; nothing on the GPU reads it now (idle).
            unsafe { std::ptr::copy_nonoverlapping(a.as_ptr(), self.db.ptr.add(self.slot_off(s) as usize), a.len()) };
        }
    }

    /// A CPU write of `bytes` at `off` of mapped `buf` (the direct path's write).
    fn cpu_write(buf: &Buf, off: u64, bytes: &[u8]) {
        assert!(off + bytes.len() as u64 <= buf.size);
        // SAFETY: inside the mapped buffer.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.ptr.add(off as usize), bytes.len()) };
    }

    fn begin(&self) -> vk::CommandBuffer {
        // SAFETY: the test's pool; freed with the pool (the device's end).
        unsafe {
            let cb = self.d.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.d.pool).command_buffer_count(1)).unwrap()[0];
            self.d.dev.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).unwrap();
            cb
        }
    }

    fn end(&self, cb: vk::CommandBuffer) {
        self.tape.end(cb);
    }

    /// Records the read of `slot` into `out[at]` (a list that picks the slot by index).
    fn read(&self, cb: vk::CommandBuffer, out: &Buf, slot: u32, at: u32) {
        let mut pc = [0u8; 16];
        pc[..8].copy_from_slice(&out.addr.to_le_bytes());
        pc[8..12].copy_from_slice(&slot.to_le_bytes());
        pc[12..].copy_from_slice(&at.to_le_bytes());
        // SAFETY: a recording command buffer; the pipeline, layout and buffers are the test's.
        unsafe {
            self.d.dev.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, self.pipe);
            let bi = [vk::DescriptorBufferBindingInfoEXT::default().address(self.db.addr).usage(vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT)];
            self.dbx.cmd_bind_descriptor_buffers(cb, &bi);
            self.dbx.cmd_set_descriptor_buffer_offsets(cb, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[0], &[0]);
            self.d.dev.cmd_push_constants(cb, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &pc);
            self.d.dev.cmd_dispatch(cb, 1, 1, 1);
        }
    }

    /// `take_setup`'s full barrier (`barrier_all`), through the tape.
    fn barrier_all(&self, cb: vk::CommandBuffer) {
        let b = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::MEMORY_WRITE).dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
        // SAFETY: a recording command buffer.
        unsafe { self.tape.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::ALL_COMMANDS, vk::PipelineStageFlags::ALL_COMMANDS, vk::DependencyFlags::empty(), &[b], &[], &[]) };
    }

    /// N's layout change (the setup's image init).
    fn layout_change(&self, cb: vk::CommandBuffer, n: &Img) {
        // SAFETY: a recording command buffer.
        unsafe { self.tape.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().image_memory_barriers(&[to_general(n.image)])) };
    }

    /// N's fill with `B` (a texture fill: a buffer-to-image copy), through the tape.
    fn fill(&self, cb: vk::CommandBuffer, n: &Img, src: &Buf) {
        let r = [vk::BufferImageCopy::default().image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).layer_count(1)).image_extent(vk::Extent3D { width: 1, height: 1, depth: 1 })];
        // SAFETY: a recording command buffer; N is in GENERAL after the layout change before it.
        unsafe { self.tape.cmd_copy_buffer_to_image(cb, src.buf, n.image, vk::ImageLayout::GENERAL, &r) };
    }

    /// The production emission: the stage's records merged, emitted and followed by their barrier.
    fn emit_stage(&self, cb: vk::CommandBuffer, stage: &mut Stage, carrier: u64, bufs: [vk::Buffer; 3]) -> Vec<Run> {
        let (c, runs, _) = stage.take().expect("records");
        assert_eq!(c, carrier);
        // SAFETY: a recording command buffer outside a render pass; runs inside their buffers.
        unsafe {
            emit(&self.tape, cb, bufs, &runs);
            barrier(&self.tape, cb);
        }
        runs
    }

    /// Submits `infos` (command buffers, a wait, a signal) in one vkQueueSubmit2.
    fn submit(&self, infos: &[(&[vk::CommandBuffer], Option<(vk::Semaphore, u64)>, Option<(vk::Semaphore, u64)>)]) {
        let cbi: Vec<Vec<vk::CommandBufferSubmitInfo>> = infos.iter().map(|(c, _, _)| c.iter().map(|&cb| vk::CommandBufferSubmitInfo::default().command_buffer(cb)).collect()).collect();
        let wi: Vec<Vec<vk::SemaphoreSubmitInfo>> = infos.iter().map(|(_, w, _)| w.iter().map(|&(s, v)| vk::SemaphoreSubmitInfo::default().semaphore(s).value(v).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)).collect()).collect();
        let si: Vec<Vec<vk::SemaphoreSubmitInfo>> = infos.iter().map(|(_, _, s)| s.iter().map(|&(s, v)| vk::SemaphoreSubmitInfo::default().semaphore(s).value(v).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)).collect()).collect();
        let subs: Vec<vk::SubmitInfo2> = (0..infos.len()).map(|i| vk::SubmitInfo2::default().command_buffer_infos(&cbi[i]).wait_semaphore_infos(&wi[i]).signal_semaphore_infos(&si[i])).collect();
        let _q = crate::dev::queue_lock();
        // SAFETY: ended command buffers of the test's device; the semaphores are timelines.
        unsafe { self.d.dev.queue_submit2(self.d.queue, &subs, vk::Fence::null()) }.expect("vkQueueSubmit2");
    }

    fn signal(&self, sem: vk::Semaphore, value: u64) {
        // SAFETY: a timeline semaphore of the test's device, signalled forward.
        unsafe { self.d.dev.signal_semaphore(&vk::SemaphoreSignalInfo::default().semaphore(sem).value(value)) }.expect("host signal");
    }

    fn idle(&self) {
        let _q = crate::dev::queue_lock();
        // SAFETY: the test's queue.
        unsafe { self.d.dev.queue_wait_idle(self.d.queue) }.expect("queue idle (device lost?)");
    }

    fn out(&self) -> Buf {
        let b = self.d.buffer(64, vk::BufferUsageFlags::STORAGE_BUFFER, true).unwrap();
        // SAFETY: the mapped output buffer.
        unsafe { std::ptr::write_bytes(b.ptr, 0, 64) };
        b
    }

    fn src_b(&self) -> Buf {
        let b = self.d.buffer(64, vk::BufferUsageFlags::TRANSFER_SRC, true).unwrap();
        // SAFETY: the mapped source buffer.
        unsafe { b.ptr.cast::<u32>().write(B) };
        b
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
}

fn range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default().aspect_mask(vk::ImageAspectFlags::COLOR).level_count(1).layer_count(1)
}

fn to_general(image: vk::Image) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::GENERAL)
        .image(image)
        .subresource_range(range())
}

fn word(b: &Buf, i: usize) -> u32 {
    // SAFETY: inside the mapped buffer; the queue is idle.
    unsafe { b.ptr.cast::<u32>().add(i).read_volatile() }
}

/// The D-1 forms of the staged arm.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    /// K and the carrier in separate submissions.
    Separate,
    /// K and the carrier in one vkQueueSubmit2.
    OneSubmit,
    /// The fill and the updates in a second, taped command buffer after the setup buffer.
    Taped,
    /// No K: the carrier with nothing before it.
    NothingBefore,
}

/// One staged D-1 case; returns (K's read, the list's read). With `big`, a merged run of at least
/// 8 KB goes to `big` beside the slot's single record, and is checked.
fn d1_staged(h: &mut H, form: Form, big: Option<&Buf>) -> (u32, u32) {
    h.reset_slots();
    let n = h.image();
    let out = h.out();
    let src = h.src_b();
    let gate = timeline(&h.d);
    let with_k = form != Form::NothingBefore;
    // K: a batch sent before the image, still to run (blocked on the gate).
    let k = h.begin();
    h.read(k, &out, SLOT, 0);
    h.end(k);
    if with_k && form != Form::OneSubmit {
        let s = h.next_serial();
        h.submit(&[(&[k], Some((gate, 1)), Some((h.tl, s)))]);
    }
    // The renderer stages N's descriptor for slot 3: the carrier is the next submission.
    let carrier = h.serial + 1;
    let mut stage = Stage { mode: 1, ..Default::default() };
    stage.push(carrier, Rec::new(0, h.slot_off(SLOT), &h.blob(n.view)).unwrap()).unwrap();
    stage.pend(SLOT, carrier);
    if let Some(big) = big {
        for i in 0..129u64 {
            let bytes: Vec<u8> = (0..64).map(|j| (i * 7 + j) as u8).collect();
            stage.push(carrier, Rec::new(2, 64 * i, &bytes).unwrap()).unwrap();
        }
        assert!(big.size >= 129 * 64);
    }
    let bufs = [h.db.buf, h.db.buf, big.map_or(h.db.buf, |b| b.buf)];
    // The carrier: setup buffer (opening barrier, layout change[, fill, updates, their barrier],
    // closing barrier), then the list that asked for N.
    let cb = h.begin();
    h.barrier_all(cb);
    h.layout_change(cb, &n);
    let mut cbs = vec![cb];
    let runs = if form == Form::Taped {
        h.barrier_all(cb);
        h.end(cb);
        let fcb = h.tape.store.open();
        h.fill(fcb, &n, &src);
        let runs = h.emit_stage(fcb, &mut stage, carrier, bufs);
        h.barrier_all(fcb);
        h.end(fcb);
        cbs.push(fcb);
        runs
    } else {
        h.fill(cb, &n, &src);
        let runs = h.emit_stage(cb, &mut stage, carrier, bufs);
        h.barrier_all(cb);
        h.end(cb);
        runs
    };
    if big.is_some() {
        assert!(runs.iter().any(|r| r.bytes.len() >= 8192), "a run of 8 KB or more");
        assert!(runs.iter().any(|r| r.bytes.len() == h.dsz && r.sel == 0), "the single record");
    }
    let list = h.begin();
    h.read(list, &out, SLOT, 1);
    h.end(list);
    cbs.push(list);
    let s = h.next_serial();
    assert_eq!(s, carrier);
    let tapes = h.tape.take(&cbs, s, h.tl);
    crate::tape::resolve(&mut cbs, tapes.as_slice());
    assert!(cbs.iter().all(|c| !crate::tape::is_virtual(*c)), "the taped buffer was replayed");
    if form == Form::OneSubmit {
        let k_serial = s;
        h.serial += 1;
        let s2 = h.serial;
        h.submit(&[(&[k], Some((gate, 1)), Some((h.tl, k_serial))), (&cbs, None, Some((h.tl, s2)))]);
    } else {
        h.submit(&[(&cbs, None, Some((h.tl, s)))]);
    }
    if with_k {
        h.signal(gate, 1);
    }
    h.idle();
    if let Some(big) = big {
        for i in 0..129u64 {
            let want: Vec<u8> = (0..64).map(|j| (i * 7 + j) as u8).collect();
            // SAFETY: inside the mapped buffer; the queue is idle.
            let got = unsafe { std::slice::from_raw_parts(big.ptr.add(64 * i as usize), 64) };
            assert_eq!(got, &want[..], "large run, record {i}");
        }
    }
    let r = (word(&out, 0), word(&out, 1));
    eprintln!("D-1 staged {form:?}{}: K read {:#010x} (A {A:#010x}), the list read {:#010x} (B {B:#010x}); runs {:?}", if big.is_some() { " + 8 KB run" } else { "" }, r.0, r.1, runs.iter().map(|r| (r.sel, r.off, r.bytes.len())).collect::<Vec<_>>());
    r
}

/// D-1 direct arm (negative control; never under the validation layers): the CPU writes N's
/// descriptor while K has not run. K must read something other than A, or the harness cannot see
/// the fault and the staged arms prove nothing.
#[test]
#[ignore = "GPU"]
fn d1_direct_arm_shows_the_fault() {
    let mut h = H::new();
    h.reset_slots();
    let n = h.image();
    let out = h.out();
    let gate = timeline(&h.d);
    let k = h.begin();
    h.read(k, &out, SLOT, 0);
    h.end(k);
    let s = h.next_serial();
    h.submit(&[(&[k], Some((gate, 1)), Some((h.tl, s)))]);
    // Today's CPU write (hold-direct's): N's bytes go into the slot at once.
    H::cpu_write(&h.db, h.slot_off(SLOT), &h.blob(n.view));
    h.signal(gate, 1);
    h.idle();
    let got = word(&out, 0);
    eprintln!("D-1 direct arm: K read {got:#010x} (A {A:#010x}, poison {POISON:#010x})");
    assert_ne!(got, A, "the direct arm did not reproduce the fault: the harness cannot see it");
    h.tape.shutdown();
}

/// D-1 staged arm, the three forms, the nothing-before variant and the large run.
#[test]
#[ignore = "GPU"]
fn d1_staged_arm_orders_the_copy_after_the_batches_before_it() {
    let mut h = H::new();
    for form in [Form::Separate, Form::OneSubmit, Form::Taped] {
        let (k, list) = d1_staged(&mut h, form, None);
        assert_eq!(k, A, "{form:?}: K read the new slot");
        assert_eq!(list, B, "{form:?}: the list that asked did not read N filled");
    }
    let (_, list) = d1_staged(&mut h, Form::NothingBefore, None);
    assert_eq!(list, B, "nothing before: the list did not read N filled");
    let big = h.d.buffer_bar(16384, vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST).expect("BAR buffer");
    let (k, list) = d1_staged(&mut h, Form::Separate, Some(&big));
    assert_eq!((k, list), (A, B), "with the 8 KB run");
    let (k, list) = d1_staged(&mut h, Form::Taped, Some(&big));
    assert_eq!((k, list), (A, B), "taped, with the 8 KB run");
    h.tape.shutdown();
}

/// D-2: neighbours in the same 64 B line (32 B apart in a resource buffer, 4 B apart in a stride
/// table) written by the CPU while the carrier waits keep their bytes; a later CPU write of the
/// staged slot itself is lost without the guard (`trap`) and kept with it.
fn d2(h: &mut H, trap: bool) {
    let u = vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT | vk::BufferUsageFlags::TRANSFER_DST;
    let res = h.d.buffer_bar(8192, u).unwrap();
    let st = h.d.buffer_bar(256, vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST).unwrap();
    // SAFETY: the mapped buffers, not in use.
    unsafe {
        std::ptr::write_bytes(res.ptr, 0x11, 8192);
        std::ptr::write_bytes(st.ptr, 0x11, 256);
    }
    let g = Geo { boff: [0, 4096], dsz: [32, 32], cnt: [64, 64] };
    let (s, nb) = (2u32, 3u32);
    let (s_off, nb_off) = (64u64, 96u64);
    let (ss_off, sn_off) = (4 * u64::from(s), 4 * u64::from(s) + 4);
    assert_eq!(slot_of(&g, 0, s_off), Some(s));
    assert_eq!(slot_of(&g, 0, nb_off), Some(nb));
    assert_eq!((s_off / 64, nb_off / 64), (1, 1), "one 64 B line");
    assert_eq!(slot_of(&g, 2, sn_off), Some(s + 1));
    let gate = timeline(&h.d);
    let carrier = h.serial + 1;
    let mut stage = Stage { mode: 1, ..Default::default() };
    let mut masks = SlotMasks::default();
    stage.push(carrier, Rec::new(0, s_off, &[0x5a; 32]).unwrap()).unwrap();
    stage.push(carrier, Rec::new(2, ss_off, &[0x5a; 4]).unwrap()).unwrap();
    stage.pend(s, carrier);
    masks.set_pending(s);
    // The carrier waits on the gate, so the CPU writes below land before its updates run.
    let cb = h.begin();
    h.barrier_all(cb);
    // The writes the guard sees while the slot is pending: the neighbours and the slot again.
    let writes: [(u8, u64, Vec<u8>); 4] = [(0, nb_off, vec![0x6b; 32]), (2, sn_off, vec![0x6b; 4]), (0, s_off, vec![0x7c; 32]), (2, ss_off, vec![0x7c; 4])];
    let mut cpu = vec![];
    for (sel, off, bytes) in &writes {
        let decided = if trap { Guard::Pass } else { guard(1, &masks, &g, *sel, *off) };
        match decided {
            Guard::Stage(slot) => {
                assert_eq!(slot, s);
                stage.push(carrier, Rec::new(*sel, *off, bytes).unwrap()).unwrap();
            }
            Guard::Pass => cpu.push((*sel, *off, bytes.clone())),
            Guard::NoSlot => panic!("no slot at {sel} +{off}"),
        }
    }
    let runs = h.emit_stage(cb, &mut stage, carrier, [res.buf, res.buf, st.buf]);
    h.barrier_all(cb);
    h.end(cb);
    let srl = h.next_serial();
    h.submit(&[(&[cb], Some((gate, 1)), Some((h.tl, srl)))]);
    for (sel, off, bytes) in &cpu {
        H::cpu_write(if *sel == 0 { &res } else { &st }, *off, bytes);
    }
    h.signal(gate, 1);
    h.idle();
    // SAFETY: inside the mapped buffers; the queue is idle.
    let (r, t) = unsafe { (std::slice::from_raw_parts(res.ptr, 256).to_vec(), std::slice::from_raw_parts(st.ptr, 64).to_vec()) };
    eprintln!("D-2 {}: slot {:02x?}.. neighbour {:02x?}.. stride {:02x?} neighbour stride {:02x?}; runs {:?}", if trap { "trap (no guard)" } else { "guard" }, &r[64..68], &r[96..100], &t[8..12], &t[12..16], runs.iter().map(|r| (r.sel, r.off, r.bytes.len())).collect::<Vec<_>>());
    assert!(r[nb_off as usize..nb_off as usize + 32].iter().all(|&b| b == 0x6b), "the neighbour slot lost its CPU bytes");
    assert!(t[sn_off as usize..sn_off as usize + 4].iter().all(|&b| b == 0x6b), "the neighbour stride entry lost its CPU bytes");
    assert!(r[32..64].iter().chain(&r[128..160]).all(|&b| b == 0x11), "bytes beside the slots changed");
    let want = if trap { 0x5a } else { 0x7c };
    assert!(r[s_off as usize..s_off as usize + 32].iter().all(|&b| b == want), "slot bytes {:02x?}, wanted {want:#x}", &r[64..96]);
    assert!(t[ss_off as usize..ss_off as usize + 4].iter().all(|&b| b == want), "stride bytes {:02x?}, wanted {want:#x}", &t[8..12]);
    h.d.free_buf(res);
    h.d.free_buf(st);
}

/// D-2, both arms: the trap (no guard: the older staged copy lands on the newer CPU write) and the
/// guard (the newer write staged behind, last record winning); neighbours intact in both.
#[test]
#[ignore = "GPU"]
fn d2_neighbours_kept_and_the_trap_closed_by_the_guard() {
    let mut h = H::new();
    d2(&mut h, true);
    d2(&mut h, false);
    h.tape.shutdown();
}
