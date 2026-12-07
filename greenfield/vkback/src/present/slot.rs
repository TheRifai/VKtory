//! One blit slot's own Vulkan objects and what happens to them when the slot's blit is done (the order of
//! the slots is ring.rs). Per slot because a submitted blit may still read or signal them: the command
//! buffer, the fence, the acquire semaphore (the blit's submission waits on it, so it is free only once that
//! blit ran), the compile line's pixels, and the screenshot copy recorded with it. The F8 panel's upload
//! buffer and the area filter's set, source view, intermediate and timestamps are per slot as well, kept by
//! their own modules by slot number (overlay.rs, present/scale.rs). `done` stays per swapchain image.
use super::{shot, Presenter};
use crate::dev::Dev;
use ash::vk;

pub(super) struct Slot {
    pub cb: vk::CommandBuffer,
    pub fence: vk::Fence,
    pub acquire: vk::Semaphore,
    /// The compile line's pixels, read by the blend draw (line.rs).
    pub panel: Option<crate::dev::Buf>,
    /// The screenshot copies recorded in this slot's blit, handed to the writer threads when it is retired.
    pub pending: Option<shot::Taken>,
}

impl Slot {
    /// A slot with its command buffer from `pool` (the presenter's).
    pub(super) fn new(d: &Dev, pool: vk::CommandPool) -> Result<Slot, String> {
        // SAFETY: plain object creation on our own device; each object made is kept in the slot at once, so a
        // failure part way leaves only objects `destroy` frees.
        unsafe {
            let mut s = Slot { cb: vk::CommandBuffer::null(), fence: vk::Fence::null(), acquire: vk::Semaphore::null(), panel: None, pending: None };
            let made = (|| -> Result<(), String> {
                s.acquire = d.dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).map_err(|e| e.to_string())?;
                s.fence = d.dev.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|e| e.to_string())?;
                s.cb = d.dev.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).map_err(|e| e.to_string())?[0];
                Ok(())
            })();
            if let Err(e) = made {
                s.destroy(&d.dev);
                return Err(e);
            }
            Ok(s)
        }
    }

    /// Frees the slot's objects (its command buffer goes with the pool). The queue must be idle and the
    /// slot retired.
    pub(super) unsafe fn destroy(&mut self, dev: &ash::Device) {
        // SAFETY: nothing submitted uses them (the caller).
        unsafe {
            if self.acquire != vk::Semaphore::null() {
                dev.destroy_semaphore(self.acquire, None);
            }
            if self.fence != vk::Fence::null() {
                dev.destroy_fence(self.fence, None);
            }
            if let Some(b) = self.panel.take() {
                dev.destroy_buffer(b.buf, None);
                dev.free_memory(b.mem, None);
            }
        }
    }
}

impl Presenter {
    /// Retires the slots whose blit is done, oldest first (ring.rs): fence reset, screenshot copies to the
    /// writer threads, filter timestamps read. Never waits. A fence that cannot be read (device lost) is an
    /// error: the presenter ends then (a lost device would otherwise read as "done" and hand unread copies on).
    pub(super) fn retire(&mut self, queued: bool, log: &mut dyn FnMut(&str)) -> Result<(), String> {
        let (dev, slots, scale) = (&self.dev, &mut self.slots, &mut self.scale);
        self.ring.retire(queued, |k| {
            let s = &mut slots[k];
            // SAFETY: the fence is ours and not in use by the submission thread (the ring leaves the queued slot alone).
            if !unsafe { dev.get_fence_status(s.fence) }.map_err(|e| format!("blit fence: {e}"))? {
                return Ok::<bool, String>(false);
            }
            // SAFETY: as above; signalled, so no pending submission uses it.
            unsafe { dev.reset_fences(&[s.fence]) }.map_err(|e| format!("blit fence reset: {e}"))?;
            if let Some(t) = s.pending.take() {
                shot::done(t);
            }
            if let Some(sc) = scale.as_mut() {
                sc.collect(k, log, "filter");
            }
            Ok(true)
        })?;
        Ok(())
    }

    /// Every slot in flight retired, oldest first, once the queue is idle (`recreate`, drop). A slot whose
    /// blit never ran (its submission failed) or whose fence cannot be read gives its screenshot up instead
    /// of handing an unwritten copy on.
    pub(super) fn retire_all(&mut self) {
        for k in self.ring.retire_all() {
            let s = &mut self.slots[k];
            // SAFETY: the queue is idle (the caller): no submission uses the fence.
            let ran = unsafe { self.dev.get_fence_status(s.fence) }.unwrap_or(false);
            // SAFETY: as above. A reset failure leaves it unsignalled or lost; the presenter ends either way
            // at the next poll.
            let _ = unsafe { self.dev.reset_fences(&[s.fence]) };
            if let Some(t) = s.pending.take() {
                if ran {
                    shot::done(t);
                } else {
                    shot::give_up(t, "its blit never ran");
                }
            }
            if let Some(sc) = self.scale.as_mut() {
                if ran {
                    sc.collect(k, &mut |l| eprintln!("{l}"), "filter");
                } else {
                    sc.forget(k);
                }
            }
        }
    }
}
