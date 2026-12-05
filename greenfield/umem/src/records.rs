//! The mapping records under the state lock: the sparse windows over title addresses, the record of
//! each mapped range (insert, carve, the runs of earlier mappings), and the range checks every mapping
//! operation (`mapping.rs`) makes first.

use crate::*;

impl Memory {
    /// Window (sparse buffer) covering a title address, created on first use.
    pub(crate) fn window(&self, st: &mut State, idx: u64) -> Result<Window> {
        if let Some(w) = st.windows.get(&idx) { return Ok(*w); }
        let want = self.drv.bias.wrapping_add(idx << WIN_SHIFT);
        let mut cap = vk::BufferOpaqueCaptureAddressCreateInfo::default().opaque_capture_address(want);
        let (flags, usage) = window_kind();
        // The chunks bound into this window are external memory (`Driver::handle`, `make_chunk`), so a
        // sparse bind of that memory needs the window to declare the same handle type
        // (VUID-VkSparseMemoryBind-memory-02730). That the driver offers it is checked at setup.
        let mut ext = vk::ExternalMemoryBufferCreateInfo::default().handle_types(self.drv.handle());
        let ci = vk::BufferCreateInfo::default().size(WIN_SIZE).flags(flags).usage(usage)
            .push_next(&mut cap).push_next(&mut ext);
        let buffer = unsafe { self.device.create_buffer(&ci, None)? };
        let da = unsafe { self.device.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buffer)) };
        // RADV adds a constant (its PRT bit) to sparse addresses; it must be the same for all windows.
        let bias = da.wrapping_sub(idx << WIN_SHIFT);
        let old = self.device_bias.swap(bias, std::sync::atomic::Ordering::Relaxed);
        if old != 0 && old != bias { return Err(Error::Setup("sparse windows got inconsistent device biases".into())); }
        let w = Window { buffer, da };
        st.windows.insert(idx, w);
        Ok(w)
    }

    /// Enter a mapping into the lookup (and queue its bind).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_mapping(&self, st: &mut State, start: usize, len: u64, block: u64, chunk: u32, chunk_off: u64, bind: bool, cpu: bool) -> Result<()> {
        let _t = crate::span!("book insert_mapping");
        let mut recs = Vec::new();
        // The run goes on into the mapping that follows if it is the chunk's next bytes (a run is always committed
        // memory in one chunk: `memory_of`; `locate_span` looks further only for a view longer than it).
        let run = len + st.maps.get(&(start + len as usize)).filter(|n| n.chunk == chunk && n.chunk_off == chunk_off + len).map_or(0, |n| n.run);
        let (mut s, e) = (start as u64, start as u64 + len);
        while s < e {
            let idx = s >> WIN_SHIFT;
            let hi = e.min((idx + 1) << WIN_SHIFT);
            let w = self.window(st, idx)?;
            // (A mapping across a window boundary gives its second record the mapping's run, an
            // overestimate by the first record's length; `locate_span` cuts at the window's end.)
            let c = &st.chunks[&chunk];
            let off = chunk_off + (s - start as u64);
            let _l = crate::span!("book lookup insert");
            let rec = self.lookup.insert(RecordData { start: s, len: hi - s, buffer: vk::Handle::as_raw(w.buffer),
                buffer_offset: s - (idx << WIN_SHIFT), device_base: w.da, run, backing: c.device_address + off,
                memory: vk::Handle::as_raw(c.memory), memory_off: off, memory_size: c.size, kind: c.kind.index() as u64 }).map_err(Error::Invalid)?;
            recs.push((rec, s, hi - s));
            s = hi;
        }
        crate::timeline::mapped(start as u64, len);
        if bind {
            let c = &st.chunks[&chunk];
            let mem = c.memory;
            let _q = crate::span!("book queue_bind");
            self.queue_bind(st, start, len, mem, chunk_off)?;
        }
        st.maps.insert(start, Mapping { len, block, recs, chunk, chunk_off, run, cpu });
        st.stats.maps_entered += 1;
        self.set_runs_before(st, start);
        st.blocks.get_mut(&block).unwrap().mappings.insert(start);
        self.check_reach(st, start, len);
        Ok(())
    }

    /// Remove every mapping part inside [s, e) from the bookkeeping. Returns
    /// the removed pieces, each with whether it is mapped for the CPU (those are replaced by
    /// reservations in the kernel; a GPU-only piece has nothing mapped to replace).
    pub(crate) fn carve(&self, st: &mut State, s: usize, e: usize, unbind: bool) -> Result<Vec<(usize, u64, bool)>> {
        let _t = crate::span!("book carve");
        let hits: Vec<usize> = st.maps.range(..e).rev()
            .take_while(|(&ms, m)| ms + m.len as usize > s).map(|(&ms, _)| ms).collect();
        let mut removed = Vec::new();
        for ms in hits {
            let m = st.maps.remove(&ms).unwrap();
            { let _l = crate::span!("book lookup remove"); for &(r, rs, rl) in &m.recs { self.lookup.remove(r, rs, rl); } }
            st.blocks.get_mut(&m.block).unwrap().mappings.remove(&ms);
            let me = ms + m.len as usize;
            removed.push((ms.max(s), (me.min(e) - ms.max(s)) as u64, m.cpu));
            crate::timeline::unmapped(ms.max(s) as u64, (me.min(e) - ms.max(s)) as u64);
            if unbind {
                let (from, to) = (ms.max(s), me.min(e));
                if st.lazy_now {
                    // Left bound on the GPU (`UMEM_LAZY_UNBIND`): unbound when its window ends, before its
                    // chunk range is freed, or replaced by a bind. The CPU view is still mapped here (the
                    // caller unmaps it after the carve): a sampled range's bytes are hashed now.
                    st.stale_count += 1;
                    // (A GPU-only piece has no CPU view to hash: never sampled.)
                    let sample = (m.cpu && st.stale_count.is_multiple_of(STALE_SAMPLE)).then(|| unsafe { content_hash(from as *const u8, to - from) });
                    let made = std::time::Instant::now();
                    st.stale.insert(from, Stale { end: to, chunk: m.chunk, chunk_off: m.chunk_off + (from - ms) as u64, made, sample });
                    st.stale_age.push_back((made, from));
                    st.stats.unbinds_left += 1;
                } else {
                    let _q = crate::span!("book queue_bind");
                    self.queue_bind(st, from, (to - from) as u64, vk::DeviceMemory::null(), 0)?;
                }
            }
            if ms < s {
                self.insert_mapping(st, ms, (s - ms) as u64, m.block, m.chunk, m.chunk_off, false, m.cpu)?;
            }
            if me > e {
                self.insert_mapping(st, e, (me - e) as u64, m.block, m.chunk, m.chunk_off + (e - ms) as u64, false, m.cpu)?;
            }
        }
        // The mappings before `s` ran into what is gone.
        self.set_runs_before(st, s);
        Ok(removed)
    }

    /// Brings the `run` of the mappings that end at `at` (and of those that run into them) up to
    /// date after the mappings from `at` on changed. Walks back while the runs change: a pool
    /// filled 64 KiB view by view in rising order rewrites every earlier view of its chunk each
    /// time (quadratic in views per chunk; counted in `Stats::run_updates`).
    fn set_runs_before(&self, st: &mut State, at: usize) {
        let _t = crate::span!("book set_runs_before");
        // Per chunk. Runs across chunks made this walk go back over whole title regions:
        // 154M rewrites for 487k mappings in vk53. `locate_span` looks across chunks only for a view longer than
        // its run (`locate_span`).
        let mut next = st.maps.get(&at).map(|m| (m.chunk, m.chunk_off, m.run));
        let mut at = at;
        loop {
            let Some((&ms, m)) = st.maps.range(..at).next_back() else { return };
            if ms + m.len as usize != at {
                return;
            }
            let run = m.len + match next { Some((c, off, r)) if c == m.chunk && off == m.chunk_off + m.len => r, _ => 0 };
            if run == m.run {
                return;
            }
            let m = st.maps.get_mut(&ms).unwrap();
            m.run = run;
            for &(r, _, _) in &m.recs {
                self.lookup.set_run(r, run);
            }
            next = Some((m.chunk, m.chunk_off, run));
            st.stats.run_updates += 1;
            at = ms;
        }
    }

    pub(crate) fn check_range(addr: usize, len: u64) -> Result<()> {
        if !(addr as u64).is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) || len == 0 { return Err(Error::Invalid("address and length must be 4 KiB aligned, length > 0")); }
        if addr as u64 + len > ADDR_LIMIT { return Err(Error::Invalid("address above 2^48")); }
        Ok(())
    }

    /// `[start, start + len)` is the caller's own address space, never a title address: victory-hle's
    /// pool window (umem.rs `reserve_window`, above 2^41 on purpose), through which our HLE writers
    /// (DirectStorage ...) reach pool pages. No shader reaches it, so the title window need not hold
    /// it, and a mapping there past the window's end is no rule-32 error. Mappings at any other address
    /// past the end still are. Ranges only grow (the window is never given back).
    pub fn host_range(&self, start: usize, len: u64) {
        self.lock_state().add_host(start, len);
    }

    /// A mapping at or past the title window's end (`TITLE_ADDRESS_BITS`) that is not the caller's own
    /// range (`host_range`): shaders reach nothing there (an address past the window gets their null
    /// view). Rule 32: loud. (The bind itself goes to another window, so buffer views and copies of it
    /// still work.)
    fn check_reach(&self, st: &State, start: usize, len: u64) {
        if start as u64 + len > 1 << TITLE_ADDRESS_BITS && !st.in_host(start, len) {
            crate::loud::fail("mapping past the end of the title window (shaders read 0 there)", || format!("umem: {start:#x}+{len:#x}, the window ends at {:#x}", 1u64 << TITLE_ADDRESS_BITS));
        }
    }
}
