#![allow(dead_code)]
use ash::vk;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use umem::*;

static GPU_TESTS: Mutex<()> = Mutex::new(());
static NEXT: AtomicUsize = AtomicUsize::new(0);

pub struct Harness {
    pub mem: std::sync::Arc<Memory>,
    pub queue: vk::Queue,
    pub pool: vk::CommandPool,
    _guard: MutexGuard<'static, ()>,
}

pub fn harness(cfg: Config) -> Harness {
    let guard = GPU_TESTS.lock().unwrap_or_else(|e| e.into_inner());
    let mem = Memory::new(cfg).expect("Memory::new");
    let d = mem.device();
    let queue = unsafe { d.get_device_queue(mem.queue_family(), 0) };
    let pool = unsafe { d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(mem.queue_family()), None).unwrap() };
    Harness { mem: std::sync::Arc::new(mem), queue, pool, _guard: guard }
}

pub fn small_cfg() -> Config {
    Config { chunk_size: 16 * MIB, vram_headroom: 256 * MIB, log: std::sync::Arc::new(|s| println!("    [log] {s}")), ..Default::default() }
}

/// A fresh 64 GiB-aligned reserved window of `len` bytes at a fixed address, between 2^44 and 2^45: a
/// window's device address is bias + address, and from 32 TiB (2^45) above the bias on it has the bit
/// RADV clears on scalar loads (an always-bound window would be read at an unmapped address there;
/// victory-hle umem.rs `reserve_window`). 64 pids x 128 GiB plus 64 calls x 64 GiB stay below 2^45.
pub fn window(len: u64) -> usize {
    let n = NEXT.fetch_add(1, Ordering::SeqCst) % 64;
    let at = 0x1000_0000_0000usize + n * 0x10_0000_0000 + (std::process::id() as usize % 64) * 0x20_0000_0000;
    reserve(Some(at), len).expect("reserve window")
}

impl Harness {
    pub fn gpu<F: FnOnce(&ash::Device, vk::CommandBuffer)>(&self, f: F) {
        let d = self.mem.device();
        unsafe {
            let cb = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1)).unwrap()[0];
            d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).unwrap();
            f(d, cb);
            let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ | vk::AccessFlags::TRANSFER_READ);
            d.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(), &[mb], &[], &[]);
            d.end_command_buffer(cb).unwrap();
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
            // As every reader of title memory: after the binds queued so far (`Memory::bind_wait`).
            let w = self.mem.bind_wait();
            let (ws, wv, st) = match w { Some((s, v)) => (vec![s], vec![v], vec![vk::PipelineStageFlags::ALL_COMMANDS]), None => (vec![], vec![], vec![]) };
            let mut tsi = vk::TimelineSemaphoreSubmitInfo::default().wait_semaphore_values(&wv);
            let cbs = [cb];
            d.queue_submit(self.queue, &[vk::SubmitInfo::default().command_buffers(&cbs).wait_semaphores(&ws).wait_dst_stage_mask(&st).push_next(&mut tsi)], fence).unwrap();
            d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
            d.destroy_fence(fence, None);
            d.free_command_buffers(self.pool, &[cb]);
        }
    }
    /// GPU copy between two CPU addresses, resolved through gpu_address_of.
    pub fn copy(&self, src: usize, dst: usize, len: u64) {
        let (sb, so, _) = self.mem.gpu_address_of(src).expect("src");
        let (db, d_o, _) = self.mem.gpu_address_of(dst).expect("dst");
        self.gpu(|d, cb| unsafe {
            d.cmd_copy_buffer(cb, sb, db, &[vk::BufferCopy { src_offset: so, dst_offset: d_o, size: len }]);
        });
    }
    pub fn fill(&self, dst: usize, len: u64, v: u32) {
        let (db, d_o, _) = self.mem.gpu_address_of(dst).expect("dst");
        self.gpu(|d, cb| unsafe { d.cmd_fill_buffer(cb, db, d_o, len, v) });
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        unsafe {
            // Our queue only (rule 35): a bind sender thread may be on its own.
            self.mem.device().queue_wait_idle(self.queue).ok();
            self.mem.device().destroy_command_pool(self.pool, None);
        }
    }
}

pub unsafe fn rd(a: usize) -> u32 { unsafe { std::ptr::read_volatile(a as *const u32) }}
pub unsafe fn wr(a: usize, v: u32) { unsafe { std::ptr::write_volatile(a as *mut u32, v) }}

/// Is the first byte at `a` readable (without faulting)? Uses write(2) to a pipe.
pub fn readable(a: usize) -> bool {
    unsafe {
        let mut fds = [0i32; 2];
        libc::pipe(fds.as_mut_ptr());
        let r = libc::write(fds[1], a as *const _, 1);
        libc::close(fds[0]);
        libc::close(fds[1]);
        r == 1
    }
}

/// Reserve a GiB-aligned range in the upper half of the title window.
pub fn window_low(len: u64) -> usize {
    const END: usize = 1 << TITLE_ADDRESS_BITS;
    const START: usize = END / 2;
    const STEP: usize = GIB as usize;
    assert!((1..=(END - START) as u64).contains(&len), "invalid test window length {len:#x}");

    // Include only starts with room for the entire range. MAP_FIXED_NOREPLACE
    // prevents collisions even when another caller is reserving a range.
    let slots = (END - START - len as usize) / STEP + 1;
    let first = NEXT.fetch_add(1, Ordering::Relaxed) % slots;
    for offset in 0..slots {
        let at = START + ((first + offset) % slots) * STEP;
        match reserve(Some(at), len) {
            Ok(addr) => return addr,
            Err(Error::Overlap) => {}
            Err(Error::Os(err)) if err.raw_os_error() == Some(libc::EEXIST) => {}
            Err(err) => panic!("cannot reserve test window at {at:#x} with length {len:#x}: {err}"),
        }
    }
    panic!("no free title test range for {len:#x} bytes below {END:#x}");
}
