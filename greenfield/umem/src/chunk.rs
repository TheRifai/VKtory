//! Chunks: the exportable device memory objects title memory is carved from (memory, buffer, device
//! address, dma-buf fd). Made without the state lock, booked under it, buried and freed when nothing
//! names them any more.

use crate::*;

impl Memory {
    /// # Safety
    ///
    /// `st` must be the state this `Memory` owns and held by the caller; the new chunk is entered
    /// into it under that lock.
    pub(crate) unsafe fn new_chunk(&self, st: &mut State, kind: Kind, size: u64, dedicated: bool) -> Result<u32> {
        // SAFETY: `size` is already priced by `can_grow` at the caller, and the chunk is entered
        // into `st` just below, so it cannot be left unbooked.
        let raw = unsafe { self.make_chunk(kind, size) }?;
        Ok(self.enter_chunk(st, kind, size, dedicated, raw))
    }

    /// A chunk's Vulkan objects (memory, buffer, device address, dma-buf fd), made without the state lock:
    /// vkAllocateMemory with the export takes ~0.7 ms (stream4 m1-old: `vk new_chunk` 1,177 ms for 1,614 calls
    /// in 5 s of the streaming phase, all inside `held pool_view`). [`Self::enter_chunk`] books it.
    ///
    /// # Safety
    ///
    /// The caller must price `size` against `can_grow` and either enter the returned chunk with
    /// [`Self::enter_chunk`] under the state lock or free it with [`Self::free_raw_chunk`] on error.
    pub(crate) unsafe fn make_chunk(&self, kind: Kind, size: u64) -> Result<RawChunk> {
        let _t = crate::span!("vk new_chunk");
        let _tag = memreport::tag(["umem chunk vram", "umem chunk gtt", "umem chunk gttwc"][kind.index()]);
        let ty = self.types[kind.index()].ok_or(Error::NoMemoryType(kind))?;
        let handle = self.drv.handle();
        let mut flags = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let mut exp = vk::ExportMemoryAllocateInfo::default().handle_types(handle);
        // SAFETY: `ty` was checked against this device's types, the export and address flags are
        // enabled features, and the allocation is owned by `self` until freed.
        let memory = unsafe { self.device.allocate_memory(&vk::MemoryAllocateInfo::default()
            .allocation_size(size).memory_type_index(ty).push_next(&mut exp).push_next(&mut flags), None) }
            .map_err(|e| if e == vk::Result::ERROR_OUT_OF_DEVICE_MEMORY || e == vk::Result::ERROR_OUT_OF_HOST_MEMORY
                { Error::OutOfMemory(kind) } else { e.into() })?;
        let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle);
        use vk::BufferUsageFlags as U;
        // SAFETY: the usage bits are supported by this device and the external-memory info names
        // the chunks' handle type enabled at creation.
        let buffer = match unsafe { self.device.create_buffer(&vk::BufferCreateInfo::default().size(size)
            .usage(U::TRANSFER_SRC | U::TRANSFER_DST | U::SHADER_DEVICE_ADDRESS | U::STORAGE_BUFFER
                | U::UNIFORM_BUFFER | U::VERTEX_BUFFER | U::INDEX_BUFFER | U::INDIRECT_BUFFER
                | U::STORAGE_TEXEL_BUFFER | U::UNIFORM_TEXEL_BUFFER)
            .push_next(&mut ext), None) } {
            Ok(b) => b,
            Err(e) => { unsafe { self.device.free_memory(memory, None) }; return Err(e.into()); }
        };
        // SAFETY: `buffer` was made above and is not bound to a memory yet.
        let req = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let fail = |e: Error| {
            // SAFETY: both handles were made in this function and are owned by it on every error path.
            unsafe { self.device.destroy_buffer(buffer, None); self.device.free_memory(memory, None) };
            e
        };
        if req.memory_type_bits & (1 << ty) == 0 { return Err(fail(Error::NoMemoryType(kind))); }
        // SAFETY: the memory's type was checked against `req` and neither handle is in use yet.
        if let Err(e) = unsafe { self.device.bind_buffer_memory(buffer, memory, 0) } { return Err(fail(e.into())); }
        // SAFETY: the buffer was created with SHADER_DEVICE_ADDRESS usage and `device_address` is enabled.
        let da = unsafe { self.device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer)) };
        // SAFETY: `memory` was allocated with the export handle type and is still owned here.
        let fd = match unsafe { self.fdx.get_memory_fd(&vk::MemoryGetFdInfoKHR::default().memory(memory)
            .handle_type(handle)) } {
            Ok(fd) => fd,
            Err(e) => return Err(fail(e.into())),
        };
        // The fd is mmapped over title addresses (`map_fd`): an opaque fd that is not a dma-buf is
        // deliberately unhandled (AGENTS.md rule 36), never mapped.
        if !dma_buf_fd(fd) {
            // SAFETY: `fd` was returned just above and is owned here.
            unsafe { libc::close(fd) };
            return Err(fail(Error::Setup("the driver's opaque memory fd is not a dma-buf (umem mmaps it): deliberately unhandled".into())));
        }
        Ok(RawChunk { memory, buffer, fd, device_address: da })
    }

    /// Frees a chunk's objects: one made by [`Self::make_chunk`] and never booked (no mapping, bind or GPU use
    /// named it), or a buried one the GPU is done with (`reap`).
    ///
    /// # Safety
    ///
    /// `raw` must come from `make_chunk` on this device, and no mapping, bind or GPU use may name it
    /// any more: closing the fd invalidates the dma-buf mapping.
    pub(crate) unsafe fn free_raw_chunk(&self, raw: RawChunk) {
        // SAFETY: `fd` is the dma-buf from this chunk and no mapping uses it per contract.
        unsafe { libc::close(raw.fd) };
        // SAFETY: the buffer and memory belong to `self.device` and are not in flight per contract.
        unsafe { self.device.destroy_buffer(raw.buffer, None) };
        unsafe { self.device.free_memory(raw.memory, None) };
    }

    /// Books a chunk made by [`Self::make_chunk`] (under the state lock).
    pub(crate) fn enter_chunk(&self, st: &mut State, kind: Kind, size: u64, dedicated: bool, raw: RawChunk) -> u32 {
        let RawChunk { memory, buffer, fd, device_address: da } = raw;
        let id = st.next_chunk;
        st.next_chunk += 1;
        bindlog::line(format_args!("chunk new {id} mem={:#x} buf={:#x} da={da:#x} size={size:#x} {kind:?}",
            vk::Handle::as_raw(memory), vk::Handle::as_raw(buffer)));
        st.chunks.insert(id, Chunk { kind, memory, buffer, fd, size, device_address: da,
            free: FreeList::new(size), dedicated });
        st.by_kind[kind.index()].push(id);
        self.held[kind.index()].fetch_add(size, Relaxed);
        st.stats.chunks_created += 1;
        id
    }

    /// # Safety
    ///
    /// `st` must be held and `id` must name a chunk of this `Memory` with no live mappings or GPU
    /// use: `unbind_stale` flushes the queued unbinds before `bury` frees the handles.
    pub(crate) unsafe fn destroy_chunk(&self, st: &mut State, id: u32) {
        self.unbind_stale(st, id, 0, u64::MAX);
        if let Some(c) = st.chunks.remove(&id) {
            bindlog::line(format_args!("chunk dead {id} da={:#x} size={:#x}", c.device_address, c.size));
            // SAFETY: the chunk was just removed from `st`, so nothing else can name it.
            unsafe { self.bury(st, RawChunk { memory: c.memory, buffer: c.buffer, fd: c.fd, device_address: c.device_address }) };
            st.by_kind[c.kind.index()].retain(|&x| x != id);
            self.held[c.kind.index()].fetch_sub(c.size, Relaxed);
            st.stats.chunks_freed += 1;
        }
    }
}
