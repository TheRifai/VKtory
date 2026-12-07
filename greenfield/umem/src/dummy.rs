//! The zero dummy: title windows that are always bound (`UMEM_SPARSE_DUMMY`).
//!
//! A window made with SPARSE_RESIDENCY costs RADV two kernel VA calls per bind and unbind: it keeps a
//! hidden second mapping of the whole range for its "scalar load from a PRT page" workaround
//! (`RADEON_FLAG_EMULATE_SPARSE_RESIDENCY`, radv_amdgpu_bo.c, Mesa 26.3.1; research
//! rdna4-sparse-residency-20261204.md §1.2). Without the flag a window must be bound whole before
//! any use (sparsemem.adoc, "Sparse Buffers and Fully-Resident Images"), and RADV makes one REPLACE
//! per bind (`virtual_bo_map`). So in this arm a window is made with SPARSE_BINDING | SPARSE_ALIASED,
//! bound whole to one 32 MiB block of zeros at creation (one batch, `Memory::window`), and an unbind
//! is a bind of the dummy at `offset % DUMMY_SIZE` (`translate`). SPARSE_ALIASED (feature
//! sparseResidencyAliased, required at setup) makes the dummy bound at many places data-consistent
//! (sparsemem.adoc, "Sparse Memory Aliasing"). The dummy is not exported: VUID-VkSparseMemoryBind-
//! memory-02730/02731 speak only of exported or imported memory, so it may be bound into a window
//! that declares the chunks' OPAQUE_FD handle type.
//!
//! A buffer without residency starts on RADV as one PRT mapping of its whole range
//! (`virtual_bo_init_mapping`), and a null bind puts PRT back (`virtual_bo_unmap`): a page left so
//! is exactly the page that hangs the GPU on a scalar load. Hence the fill goes through the bind
//! timeline ahead of every reader (`Memory::enqueue`), and no null bind is ever sent in this arm
//! (`translate`, the assert in `enqueue`).
//!
//! What it changes for the title: a hole reads the dummy's zeros (as an unbound page read zeros,
//! residencyNonResidentStrict), but a GPU write into a hole is no longer dropped: it lands in the
//! dummy and shows in every hole at the same offset modulo 32 MiB. vkback checks the dummy for
//! non-zero words (flatviews.rs, the zero-check) and fails loudly on a hit (rule 32).
//!
//! Measured (TESTLOG T28-resid-probe, residency-probe/probe.txt, tests/sparse_cost_probe.rs on
//! diag-sparse-residency): vkQueueBindSparse CPU time per op 50-52 % lower at 0-131k bound ranges,
//! window creation 378-387 ms -> 200-201 ms (4-5 ms create plus ~196 ms fill). In the game it cut sparse-bind
//! time 61-77 % and the p99 frame time in city and prison (docs/learnings/flatva.md).
use crate::{Error, Result, MIB};
use ash::vk;

/// `UMEM_SPARSE_DUMMY` (ab, default 1; read once, at `Memory::new`): 1 = the title windows are
/// always bound (SPARSE_ALIASED, holes bound to the zero dummy, unbind = bind the dummy); 0 = today's
/// residency windows (SPARSE_RESIDENCY, null unbinds, no dummy), byte for byte. Any other value stops
/// the start. Owner: umem (always-bound windows, reviews/fable-residency-plan-20261204.md). Reason:
/// the A/B of the gate in that ruling, both arms from one binary. Removal: removed with the residency
/// path once the gate has passed (rule 2: the question is answered; rule 33: one path); dropped with
/// this whole change if it fails.
pub(crate) fn wanted() -> std::result::Result<bool, String> {
    static ON: std::sync::OnceLock<std::result::Result<bool, String>> = std::sync::OnceLock::new();
    ON.get_or_init(|| parse(std::env::var("UMEM_SPARSE_DUMMY").ok().as_deref())).clone()
}

/// The switch's value from its text (None: not set).
fn parse(v: Option<&str>) -> std::result::Result<bool, String> {
    match v.map(str::trim) {
        None | Some("1") => Ok(true),
        Some("0") => Ok(false),
        Some(x) => Err(format!("UMEM_SPARSE_DUMMY is 0 or 1, not {x:?}")),
    }
}

/// The dummy's size: what a hole shows repeats every this many bytes. 32 MiB: 4,096 binds fill a
/// 128 GiB window (the probe's 196 ms), and the merged unbinds stop at its boundaries.
pub const DUMMY_SIZE: u64 = 32 * MIB;

/// The dummy as vkback sees it (the zero-check): a plain buffer over the dummy's memory.
#[derive(Clone, Copy, Debug)]
pub struct ZeroDummy {
    pub buffer: vk::Buffer,
    pub device_address: u64,
    pub size: u64,
}

/// The dummy's objects, owned by `Memory` (made in `Memory::new`, freed in its drop after the windows).
pub(crate) struct Dummy {
    pub(crate) memory: vk::DeviceMemory,
    buffer: vk::Buffer,
    addr: u64,
}

impl Dummy {
    pub(crate) fn view(&self) -> ZeroDummy {
        ZeroDummy { buffer: self.buffer, device_address: self.addr, size: DUMMY_SIZE }
    }

    /// Makes the dummy and zeroes it (vkCmdFillBuffer on `queue`, waited for with a fence), before
    /// the `Memory` is shared: nothing else uses the device or the queue yet.
    ///
    /// # Safety
    ///
    /// `device` must be live and own `queue` (of family `family`); no other thread may use the queue
    /// during the call. `window` is the windows' create info (flags, usage, handle type).
    pub(crate) unsafe fn make(device: &ash::Device, mp: &vk::PhysicalDeviceMemoryProperties, queue: vk::Queue, family: u32,
                              window: (vk::BufferCreateFlags, vk::BufferUsageFlags), handle: vk::ExternalMemoryHandleTypeFlags) -> Result<Dummy> {
        let (flags, usage) = window;
        let win_size = 1u64 << crate::WIN_SHIFT;
        // What a window accepts, from its create info (the windows are made later, `Memory::window`).
        let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle);
        let wci = vk::BufferCreateInfo::default().size(win_size).flags(flags).usage(usage).push_next(&mut ext);
        let mut wreq = vk::MemoryRequirements2::default();
        // SAFETY: a query on a live device with a valid create info.
        unsafe { device.get_device_buffer_memory_requirements(&vk::DeviceBufferMemoryRequirements::default().create_info(&wci), &mut wreq) };
        let wreq = wreq.memory_requirements;
        // Binds of the dummy are at offsets that are multiples of 32 MiB in a window whose size is
        // too (VUID-VkSparseMemoryBind-resourceOffset-09491: offsets and sizes are multiples of the alignment).
        if !DUMMY_SIZE.is_multiple_of(wreq.alignment) || !win_size.is_multiple_of(wreq.alignment) {
            return Err(Error::Setup(format!("the window's sparse alignment {:#x} does not divide 32 MiB and the window size: the zero dummy cannot be bound", wreq.alignment)));
        }
        use vk::BufferUsageFlags as U;
        let pci = vk::BufferCreateInfo::default().size(DUMMY_SIZE)
            .usage(U::TRANSFER_SRC | U::TRANSFER_DST | U::STORAGE_BUFFER | U::SHADER_DEVICE_ADDRESS);
        // SAFETY: a plain buffer on a live device, destroyed on every error path below.
        let buffer = unsafe { device.create_buffer(&pci, None)? };
        // SAFETY: `buffer` was just made and is not bound yet.
        let preq = unsafe { device.get_buffer_memory_requirements(buffer) };
        let bits = wreq.memory_type_bits & preq.memory_type_bits;
        type F = vk::MemoryPropertyFlags;
        let of = |want: F, not: F| (0..mp.memory_type_count).find(|&i| bits & (1 << i) != 0
            && mp.memory_types[i as usize].property_flags.contains(want) && !mp.memory_types[i as usize].property_flags.intersects(not));
        // Plain device-local memory (no CPU access needed: the GPU zeroes and reads it).
        let Some(ty) = of(F::DEVICE_LOCAL, F::HOST_VISIBLE).or_else(|| of(F::DEVICE_LOCAL, F::empty())) else {
            // SAFETY: made above, never bound or used.
            unsafe { device.destroy_buffer(buffer, None) };
            return Err(Error::Setup("no device-local memory type serves both the windows and a plain buffer: no zero dummy".into()));
        };
        let _tag = crate::memreport::tag("umem zero dummy");
        let mut af = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        // SAFETY: `ty` is one of this device's types; not exported (see the head of this file).
        let memory = match unsafe { device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(DUMMY_SIZE)
            .memory_type_index(ty).push_next(&mut af), None) } {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: made above, never bound or used.
                unsafe { device.destroy_buffer(buffer, None) };
                return Err(e.into());
            }
        };
        let d = Dummy { memory, buffer, addr: 0 };
        // SAFETY: both objects are this device's, unused, and the type was checked against the buffer.
        if let Err(e) = unsafe { device.bind_buffer_memory(buffer, memory, 0) } {
            // SAFETY: made above and never used by the GPU.
            unsafe { d.destroy(device) };
            return Err(e.into());
        }
        // SAFETY: SHADER_DEVICE_ADDRESS usage, memory allocated with DEVICE_ADDRESS, bufferDeviceAddress enabled.
        let addr = unsafe { device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer)) };
        let d = Dummy { addr, ..d };
        // SAFETY: the caller owns the queue for the call; the fence wait ends every use of the pool.
        if let Err(e) = unsafe { zero(device, queue, family, buffer) } {
            // SAFETY: `zero` waited for its fence or never submitted; nothing else names the objects.
            unsafe { d.destroy(device) };
            return Err(e.into());
        }
        Ok(d)
    }

    /// # Safety
    ///
    /// No window may bind the memory any more and no GPU work may use either object (the windows go
    /// first, `Memory`'s drop).
    pub(crate) unsafe fn destroy(&self, device: &ash::Device) {
        // SAFETY: per the contract.
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

/// vkCmdFillBuffer of zeros over `buffer`, submitted on `queue` and waited for.
///
/// # Safety
///
/// As [`Dummy::make`]: the caller owns the queue for the call.
unsafe fn zero(device: &ash::Device, queue: vk::Queue, family: u32, buffer: vk::Buffer) -> ash::prelude::VkResult<()> {
    // SAFETY: objects of this call only, all destroyed before it returns; the fence wait comes first.
    unsafe {
        let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family), None)?;
        let fence = match device.create_fence(&vk::FenceCreateInfo::default(), None) {
            Ok(f) => f,
            Err(e) => { device.destroy_command_pool(pool, None); return Err(e); }
        };
        let r = (|| {
            let cb = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1))?[0];
            device.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))?;
            device.cmd_fill_buffer(cb, buffer, 0, DUMMY_SIZE, 0);
            // The fill is made available to every later reader through the windows (all device work
            // after the fence: the binds, then the reader's submissions).
            let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
            device.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::ALL_COMMANDS, vk::DependencyFlags::empty(), &[mb], &[], &[]);
            device.end_command_buffer(cb)?;
            let cbs = [cb];
            device.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], fence)?;
            device.wait_for_fences(&[fence], true, u64::MAX)
        })();
        device.destroy_fence(fence, None);
        device.destroy_command_pool(pool, None);
        r
    }
}

/// The binds that make `[off, off + size)` of a window "unbound" in this arm: the dummy at memory
/// offset `offset % DUMMY_SIZE`, one piece per 32 MiB block it touches (a piece never crosses a
/// block's end, so the dummy's offsets stay inside it). Neighbouring pieces of one block have
/// contiguous memory offsets and merge (`binds::merge_adjacent`); at a block's end the offset goes
/// back to 0, so a merge stops there by itself.
pub(crate) fn pieces(off: u64, size: u64, dummy: vk::DeviceMemory) -> Vec<vk::SparseMemoryBind> {
    let mut v = Vec::with_capacity(size.div_ceil(DUMMY_SIZE) as usize + 1);
    let (mut s, e) = (off, off + size);
    while s < e {
        let n = (DUMMY_SIZE - s % DUMMY_SIZE).min(e - s);
        v.push(vk::SparseMemoryBind { resource_offset: s, size: n, memory: dummy, memory_offset: s % DUMMY_SIZE, flags: vk::SparseMemoryBindFlags::empty() });
        s += n;
    }
    v
}

/// Replaces every unbind (null memory) of a window's batch by binds of the dummy (`pieces`); the
/// other binds stay as they are. `queue_bind`, `drop_pending`, the lazy-unbind entries and the bind
/// log keep null as "unbind": only what leaves for the GPU changes (`Memory::prepare`).
pub(crate) fn translate(binds: &mut Vec<vk::SparseMemoryBind>, dummy: vk::DeviceMemory) {
    if !binds.iter().any(|b| b.memory == vk::DeviceMemory::null()) {
        return;
    }
    let old = std::mem::take(binds);
    for b in old {
        if b.memory == vk::DeviceMemory::null() {
            binds.extend(pieces(b.resource_offset, b.size, dummy));
        } else {
            binds.push(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    const D: u64 = 0xd0;

    fn b(off: u64, size: u64, mem: u64, moff: u64) -> vk::SparseMemoryBind {
        vk::SparseMemoryBind { resource_offset: off, size, memory: vk::DeviceMemory::from_raw(mem), memory_offset: moff, flags: vk::SparseMemoryBindFlags::empty() }
    }

    /// Unit test 6 of the ruling: the pieces cover the range exactly, none crosses a 32 MiB boundary,
    /// their offsets are `resource_offset % 32 MiB`, none has null memory; real binds pass unchanged.
    #[test]
    fn unbinds_become_dummy_pieces_that_cover_the_range_and_never_cross_a_block() {
        let dummy = vk::DeviceMemory::from_raw(D);
        let cases = [(0, 64 << 10), (DUMMY_SIZE - (64 << 10), 128 << 10), (3 * DUMMY_SIZE + 4096, 2 * DUMMY_SIZE), (5 * DUMMY_SIZE, DUMMY_SIZE),
            (0, 1 << crate::WIN_SHIFT), ((1 << crate::WIN_SHIFT) - 4096, 4096)];
        for (off, size) in cases {
            let mut v = vec![b(off, size, 0, 0)];
            translate(&mut v, dummy);
            let mut at = off;
            for p in &v {
                assert_eq!(p.resource_offset, at, "{off:#x}+{size:#x}: pieces in order, no gap or overlap");
                assert_eq!(p.memory, dummy, "no null memory");
                assert_eq!(p.memory_offset, p.resource_offset % DUMMY_SIZE);
                assert!(p.memory_offset + p.size <= DUMMY_SIZE, "{off:#x}+{size:#x}: a piece crosses a 32 MiB boundary");
                at += p.size;
            }
            assert_eq!(at, off + size, "the pieces cover the range exactly");
        }
        let mut whole = vec![b(0, 1 << crate::WIN_SHIFT, 0, 0)];
        translate(&mut whole, dummy);
        assert_eq!(whole.len(), 4096, "a window's fill: 4,096 binds of 32 MiB");
        assert!(whole.iter().all(|p| p.memory_offset == 0 && p.size == DUMMY_SIZE));
        // Real binds are kept; an unbind across a boundary becomes two pieces; adjacent unbinds inside one
        // block merge back into one (`merge_adjacent`), across a boundary they do not.
        let mut v = vec![b(0x1000, 0x1000, 7, 0x3000), b(DUMMY_SIZE - 0x1000, 0x2000, 0, 0), b(0x10_0000, 0x1_0000, 0, 0), b(0x11_0000, 0x1_0000, 0, 0)];
        translate(&mut v, dummy);
        assert_eq!(v.len(), 5);
        assert_eq!((v[0].memory.as_raw(), v[0].memory_offset), (7, 0x3000));
        crate::binds::merge_adjacent(&mut v);
        let got: Vec<_> = v.iter().map(|x| (x.resource_offset, x.size, x.memory.as_raw(), x.memory_offset)).collect();
        assert_eq!(got, vec![(0x1000, 0x1000, 7, 0x3000), (0x10_0000, 0x2_0000, D, 0x10_0000), (DUMMY_SIZE - 0x1000, 0x1000, D, DUMMY_SIZE - 0x1000), (DUMMY_SIZE, 0x1000, D, 0)]);
    }

    #[test]
    fn the_switch_is_0_or_1_and_nothing_else() {
        assert_eq!(parse(None), Ok(true));
        assert_eq!(parse(Some("1")), Ok(true));
        assert_eq!(parse(Some(" 0 ")), Ok(false));
        assert!(parse(Some("yes")).is_err());
        assert!(parse(Some("")).is_err());
    }
}
