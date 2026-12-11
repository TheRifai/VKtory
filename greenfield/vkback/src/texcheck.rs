//! Live diagnostic (`<VKB_LIVE_SHOT>.texcheck`): do the textures filled from title memory hold what
//! that memory holds now? For every GPU-filled texture some slot shows, the detile pass runs again
//! from title memory into one readback buffer and the image is copied into another with the same
//! regions; the two are compared per subresource. A texture that differs while not marked dirty
//! is stale (a write was not seen); one that matches but looks wrong on screen is wrong upstream
//! (the title memory itself, or how it is viewed). RenderDoc shows the image, not our detile of the
//! title's bytes at that moment, hence this. Owner: textures agent; remove once the texture refresh is
//! proven (no stale textures in a world run).
use crate::{VulkanBackend, GPU_FILLED};
use ash::vk;

/// One queued in-place image: the image's bytes and the title's bytes, each copied by the GPU into a
/// readback buffer of `len` bytes in the same submission.
struct Item {
    id: u64,
    image: crate::dev::Buf,
    title: crate::dev::Buf,
    len: u64,
    address: u64,
    pitch: u64,
    /// Bytes of a row the image holds (`w * bpp`); the rest of the `pitch` is padding no image copy writes.
    row: u64,
    w: u32,
    h: u32,
}

/// Readbacks queued by a texcheck trigger, compared at a later present without waiting on the renderer
/// thread (a 5 s wait there can trip the title's own timeout while it is still at the menus).
#[derive(Default)]
pub(crate) struct InPlacePending {
    serial: u64,
    presents: u32,
    items: Vec<Item>,
}

/// Bytes compared per submission.
const BATCH: u64 = 256 << 20;

/// The main pass's time by phase (`texcheck timing` line).
#[derive(Default)]
struct PassTimes {
    prepare: std::time::Duration,
    alloc: std::time::Duration,
    submit: std::time::Duration,
    /// The CPU compare, the report lines and the files (`files` is also given apart).
    compare: std::time::Duration,
    files: std::time::Duration,
    free: std::time::Duration,
    buffers: u64,
    batches: u64,
    bytes: u64,
}

impl PassTimes {
    /// `main` is the main pass, `in_place` the in-place pass's queueing (its compare comes at a later
    /// present). The memory type is a device-wide test, not the type each buffer got.
    fn line(&self, main: std::time::Duration, in_place: std::time::Duration, d: &crate::dev::Dev) -> String {
        let ms = |t: std::time::Duration| t.as_secs_f64() * 1e3;
        let cached = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
        format!(
            "texcheck timing: main pass {:.0} ms inside one present; in-place queueing {:.0} ms; fill prepare {:.0} ms; readback buffers {:.0} ms ({} made; device has a host-cached coherent type: {}); submissions {:.0} ms ({}); compare {:.0} ms over {} MB (of which files {:.0} ms); free {:.0} ms",
            ms(main),
            ms(in_place),
            ms(self.prepare),
            ms(self.alloc),
            self.buffers,
            if d.find_mem(u32::MAX, cached).is_some() { "yes" } else { "no (write-combined fallback)" },
            ms(self.submit),
            self.batches,
            ms(self.compare),
            self.bytes >> 20,
            ms(self.files),
            ms(self.free),
        )
    }
}

impl VulkanBackend {
    /// Runs the check; returns the report lines. Writes the worst textures' two contents to
    /// `<dir>/texcheck-<id>-{title,image}.bin`.
    pub fn tex_check(&mut self, dir: &std::path::Path) -> Vec<String> {
        let mut out = vec![];
        // Not device_wait_idle: submissions held behind the title's waits never finish (t2 hung here).
        self.flush_setup();
        // The fill ring stays out of it: its pieces are tagged with the next timeline serial, which
        // no submission here reaches, so a full ring waited forever (t3 hung here). Each fill gets a
        // staging buffer of its own (in `temps`, freed per batch).
        let ring = self.fill_ring.take();
        let live = std::mem::replace(&mut self.live, false);
        let ids: Vec<u64> = self
            .tex_keys
            .iter()
            .filter(|(id, (_, v))| *v == GPU_FILLED && self.img_slots.get(id).is_some_and(|s| !s.is_empty()) && self.fill_info.contains_key(id))
            .map(|(&id, _)| id)
            .collect();
        let (mut same, mut differ, mut differ_dirty, mut failed) = (0u64, 0u64, 0u64, 0u64);
        let mut worst: Vec<(f64, u64)> = vec![];
        // Where the pass's time goes (one "texcheck timing" line): it runs inside a present, so its length
        // is how long the renderer stops.
        let t_all = crate::tick::Tick::now();
        let mut tm = PassTimes::default();
        let mut i = 0;
        while i < ids.len() {
            // One batch: fills prepared, readback buffers made, one submission, compare.
            let (mut temps, mut work) = (vec![], vec![]);
            let mut batch: Vec<(u64, crate::dev::Buf, crate::dev::Buf, u64)> = vec![];
            let mut bytes = 0u64;
            while i < ids.len() && bytes < BATCH {
                let id = ids[i];
                i += 1;
                let (Some(img), Some(info)) = (self.images.get(&id).copied(), self.fill_info.get(&id).cloned()) else { continue };
                let n0 = work.len();
                let t = crate::tick::Tick::now();
                let prepared = self.gpu_fill_prepare(&img, &info, &mut temps, &mut work, false, true);
                tm.prepare += t.elapsed();
                if !matches!(prepared, Ok(crate::fill::Prepared::Yes)) || work.len() != n0 + 1 {
                    failed += 1;
                    continue;
                }
                self.gpu_filled -= 1;
                let len = work[n0].bytes;
                // Host-cached readbacks: the compare below reads every byte on the CPU, and the plain
                // `buffer(.., true)` type is write-combined on RADV, whose uncached reads stopped the
                // renderer for ~170 s in the city (research/texcheck-stall-20261211.md).
                let t = crate::tick::Tick::now();
                let (a, b) = (self.d.buffer_readback(len, vk::BufferUsageFlags::TRANSFER_DST), self.d.buffer_readback(len, vk::BufferUsageFlags::TRANSFER_DST));
                tm.alloc += t.elapsed();
                let (a, b) = match (a, b) {
                    (Ok(a), Ok(b)) => (a, b),
                    (a, b) => {
                        for buf in [a, b].into_iter().flatten() {
                            self.d.free_buf(buf);
                        }
                        work.pop();
                        failed += 1;
                        continue;
                    },
                };
                tm.buffers += 2;
                bytes += len;
                batch.push((id, a, b, len));
            }
            let layout = self.detile.1;
            let t = crate::tick::Tick::now();
            let r = self.one_shot_timed(|cb| unsafe {
                let d = &self.d;
                crate::fill::record_detile(d, layout, cb, &work);
                for (w, (_, a, b, len)) in work.iter().zip(&batch) {
                    d.dev.cmd_copy_buffer(cb, w.lin, a.buf, &[vk::BufferCopy { src_offset: w.lin_off, dst_offset: 0, size: *len }]);
                    let regions: Vec<_> = w.regions.iter().map(|r| r.buffer_offset(r.buffer_offset - w.lin_off)).collect();
                    d.dev.cmd_copy_image_to_buffer(cb, w.image, vk::ImageLayout::GENERAL, b.buf, &regions);
                }
                let bar = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ);
                d.dev.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[bar], &[], &[]);
            });
            tm.submit += t.elapsed();
            tm.batches += 1;
            if let Err(e) = r {
                out.push(format!("texcheck: submission failed: {e}"));
                break;
            }
            for (w, (id, a, b, len)) in work.iter().zip(batch) {
                let t = crate::tick::Tick::now();
                tm.bytes += len;
                let info = self.fill_info[&id].clone();
                let (ta, tb) = unsafe { (std::slice::from_raw_parts(a.ptr, len as usize), std::slice::from_raw_parts(b.ptr, len as usize)) };
                // Per subresource: bytes that differ (only those the image holds).
                let mut per = vec![];
                let mut total = (0u64, 0u64);
                let img = self.images[&id];
                for s in info.subresources.iter().filter(|s| img.level(s.mip).is_some() && s.layer < img.layers) {
                    let (o, n) = (s.offset as usize, s.size as usize);
                    if o + n > ta.len() {
                        continue;
                    }
                    let d = ta[o..o + n].iter().zip(&tb[o..o + n]).filter(|(x, y)| x != y).count();
                    total.0 += d as u64;
                    total.1 += n as u64;
                    if d != 0 {
                        per.push(format!("m{}l{} {:.0}%", s.mip, s.layer, 100.0 * d as f64 / n.max(1) as f64));
                    }
                }
                let dirty = self.texw.dirty.contains(&id);
                if total.0 == 0 {
                    same += 1;
                } else {
                    if dirty {
                        differ_dirty += 1;
                    } else {
                        differ += 1;
                    }
                    let frac = total.0 as f64 / total.1.max(1) as f64;
                    let frame::texture::Source::TitleMemory { address, tiled_bytes } = info.source else { unreachable!() };
                    out.push(format!(
                        "texcheck: {id:#x} differs {:.1}%{} at {address:#x}+{tiled_bytes:#x} fmt {} {}x{}x{} mips {} layers {} {:?}: {}",
                        frac * 100.0,
                        if dirty { " (dirty)" } else { "" },
                        info.format,
                        info.width,
                        info.height,
                        info.depth,
                        info.mips,
                        info.layers,
                        info.tiling,
                        per.join(" ")
                    ));
                    worst.push((frac, id));
                    if worst.len() <= 6 {
                        let tf = crate::tick::Tick::now();
                        let _ = std::fs::write(dir.join(format!("texcheck-{id:x}-title.bin")), ta);
                        let _ = std::fs::write(dir.join(format!("texcheck-{id:x}-image.bin")), tb);
                        tm.files += tf.elapsed();
                    }
                }
                let _ = w;
                tm.compare += t.elapsed();
                let t = crate::tick::Tick::now();
                self.d.free_buf(a);
                self.d.free_buf(b);
                tm.free += t.elapsed();
            }
            let t = crate::tick::Tick::now();
            for t in temps {
                self.d.free_buf(t);
            }
            tm.free += t.elapsed();
        }
        self.fill_ring = ring;
        self.live = live;
        out.push(format!(
            "texcheck: {} textures shown and GPU-filled: same {same}, differ {differ} (not dirty) + {differ_dirty} (dirty, refill pending), not checked {failed}",
            ids.len()
        ));
        let main = t_all.elapsed();
        let t = crate::tick::Tick::now();
        let in_place = self.texcheck_inplace_start();
        out.push(tm.line(main, t.elapsed(), &self.d));
        out.extend(in_place);
        out
    }

    /// Queues the in-place readbacks. In-place images have no memory of their own and are not in the
    /// arena (`mem_report`'s test); no `get_image_subresource_layout` call, so no VUID-07790 on an
    /// optimal image. Both sides are copied on the GPU through the live setup path; completion is polled
    /// at presents.
    ///
    /// The title side is read through umem's buffer, never by the CPU at the title address: many in-place
    /// textures sit in the title's GPU-only view spaces (console protection 0x800), where umem maps nothing
    /// for the CPU (`pool_view_gpu_only`), and `locate_span` answers only that the GPU has the bytes: a CPU
    /// read there faults. Both copies in one submission also read the same bytes, whatever the title unviews
    /// later.
    pub(crate) fn texcheck_inplace_start(&mut self) -> Vec<String> {
        let mut out = vec![];
        if !self.tex_in_place.texcheck.items.is_empty() {
            return vec!["texcheck in place: the previous pass is still pending".into()];
        }
        let shown: Vec<u64> = self.images.iter()
            .filter(|(id, img)| self.tex_in_place.layouts.contains_key(&img.image)
                && self.img_slots.get(*id).is_some_and(|s| !s.is_empty()))
            .map(|(id, _)| *id).collect();
        let mut items = vec![];
        let (mut failed, mut short) = (0u64, 0u64);
        for id in shown {
            let Some(img) = self.images.get(&id).copied() else { continue };
            let Some(&(address, pitch, len, w, h)) = self.tex_in_place.layouts.get(&img.image) else { continue };
            // One buffer range must hold all `len` bytes: `locate_span` finds the first byte's record, and
            // `remaining` says how far the GPU range goes from there.
            let Some(loc) = self.tm.as_ref().and_then(|tm| tm.locate_span(address, len)).filter(|l| len != 0 && l.remaining >= len) else {
                short += 1;
                failed += 1;
                continue;
            };
            let (image, title) = match (self.d.buffer_readback(len, vk::BufferUsageFlags::TRANSFER_DST), self.d.buffer_readback(len, vk::BufferUsageFlags::TRANSFER_DST)) {
                (Ok(a), Ok(b)) => (a, b),
                (a, b) => {
                    for buf in [a, b].into_iter().flatten() {
                        self.d.free_buf(buf);
                    }
                    failed += 1;
                    continue;
                },
            };
            let copy = vk::BufferImageCopy::default()
                .buffer_offset(0)
                // The title's rows are `pitch` bytes apart (256-byte padded): the buffer takes the same rows,
                // so both sides compare row for row (0 would pack the rows tightly).
                .buffer_row_length((pitch / u64::from(img.bpp)) as u32)
                .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(vk::ImageAspectFlags::COLOR).mip_level(0).base_array_layer(0).layer_count(1))
                .image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
            let raw = vk::BufferCopy { src_offset: loc.offset, dst_offset: 0, size: len };
            // SAFETY: `cb` is recording; the image is alive in GENERAL (in place), `loc.buffer` is umem's (a
            // transfer source) and holds `len` bytes from `loc.offset` (`remaining` checked above), and both
            // readback buffers are transfer destinations of `len` bytes.
            let recorded = self.record_setup(|d, cb| unsafe {
                d.dev.cmd_copy_image_to_buffer(cb, img.image, vk::ImageLayout::GENERAL, image.buf, &[copy]);
                d.dev.cmd_copy_buffer(cb, loc.buffer, title.buf, &[raw]);
                let bar = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ);
                d.dev.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[bar], &[], &[]);
            });
            if recorded.is_err() {
                self.d.free_buf(image);
                self.d.free_buf(title);
                failed += 1;
                continue;
            }
            items.push(Item { id, image, title, len, address, pitch, row: u64::from(w) * u64::from(img.bpp), w, h });
        }
        if !items.is_empty() {
            self.flush_setup();
            self.tex_in_place.texcheck = InPlacePending { serial: self.serial, presents: 0, items };
        }
        out.push(format!(
            "texcheck in place: {} images queued for readback, {failed} not queued ({short} of them: title bytes not one GPU range)",
            self.tex_in_place.texcheck.items.len()
        ));
        out
    }

    /// Called at every present; compares a queued pass only once its timeline serial is reached.
    /// No waiting, no bound on presents except dropping the buffers after 300.
    pub(crate) fn texcheck_inplace_poll(&mut self) -> Vec<String> {
        if self.tex_in_place.texcheck.items.is_empty() {
            return vec![];
        }
        // SAFETY: the renderer's own timeline semaphore, alive for the backend's life.
        let done = unsafe { self.d.dev.get_semaphore_counter_value(self.timeline) }.unwrap_or(0) >= self.tex_in_place.texcheck.serial;
        if !done {
            self.tex_in_place.texcheck.presents += 1;
            if self.tex_in_place.texcheck.presents > 300 {
                let p = std::mem::take(&mut self.tex_in_place.texcheck);
                for it in p.items {
                    self.d.free_buf(it.image);
                    self.d.free_buf(it.title);
                }
                return vec!["texcheck in place: readback never completed, buffers dropped".into()];
            }
            return vec![];
        }
        let pending = std::mem::take(&mut self.tex_in_place.texcheck);
        let mut out = vec![];
        let (mut same, mut differ) = (0u64, 0u64);
        for it in pending.items {
            // SAFETY: both are mapped readback buffers of `len` bytes whose copies the timeline says are done.
            let (image, title) = unsafe { (std::slice::from_raw_parts(it.image.ptr, it.len as usize), std::slice::from_raw_parts(it.title.ptr, it.len as usize)) };
            // Both sides are the same 256-byte-padded linear rows (the image is bound over the title bytes);
            // only the `row` bytes the image holds are compared.
            let (pitch, row) = (it.pitch as usize, it.row as usize);
            let mut differing = 0usize;
            let mut total = 0usize;
            for y in 0..it.h as usize {
                let at = y * pitch;
                if at + row > image.len() {
                    break;
                }
                differing += image[at..at + row].iter().zip(&title[at..at + row]).filter(|(a, b)| a != b).count();
                total += row;
            }
            if differing == 0 {
                same += 1;
            } else {
                differ += 1;
                out.push(format!("texcheck in place: {:#x} differs {:.2}% ({differing}/{total}) at {:#x} {}x{} pitch {pitch}",
                    it.id, 100.0 * differing as f64 / total.max(1) as f64, it.address, it.w, it.h));
            }
            self.d.free_buf(it.image);
            self.d.free_buf(it.title);
        }
        out.push(format!("texcheck in place: {same} images match the title's bytes, {differ} differ"));
        out
    }
}

#[cfg(test)]
mod tests {
    use frame::d3d::ResourceDesc;
    use frame::texture::{TexKey, TextureInfo};

    /// The in-place pass over a texture in a GPU-only view (nothing mapped for the CPU, as the title's 0x800
    /// view spaces): the title side is copied on the GPU, so the pass compares instead of faulting on the
    /// first byte (the city and boat cores of 2026-12-05). The rows are 400 bytes in a 512-byte pitch: the
    /// padding no image copy writes is not compared. Needs the GPU (umem's device):
    /// `cargo test -p vkback --lib -- --ignored texcheck --test-threads=1`.
    #[test]
    #[ignore = "needs the GPU (umem device)"]
    fn texcheck_in_place_reads_a_gpu_only_view_on_the_gpu() {
        let mem = std::sync::Arc::new(umem::Memory::new(umem::Config { full_features: true, ..Default::default() }).expect("umem"));
        let w = umem::reserve(Some(0x2b00_0000_0000), 256 << 20).expect("reserve");
        let pool = mem.create_pool(umem::Kind::GttCached, 64 << 20, 4 << 20).unwrap();
        let (cpu, gpu) = (w, w + (128 << 20));
        mem.pool_view(pool, 0, 64 << 10, cpu).unwrap();
        mem.pool_view_gpu_only(pool, 0, 64 << 10, gpu, None).unwrap();
        // The texture's bytes, written through the CPU view of the same pages (padding included).
        for i in 0..64usize << 10 {
            unsafe { ((cpu + i) as *mut u8).write_volatile((i * 7 + i / 512) as u8) };
        }
        let dir = std::env::temp_dir().join("vkback-texcheck");
        let tools = crate::shader::Tools::live(None, dir.join("tr"), dir.join("none"), dir.join("none"), crate::shader::Host::probe().expect("host"));
        let cfg = crate::Config { tools, capture: dir, shaders: vec![], skip_upload: Default::default(), heap_slots: crate::layout::HEAP_SLOTS, heap_addrs: Default::default() };
        let dev = crate::dev::Dev::from_umem(mem.clone()).expect("dev");
        let mut be = crate::VulkanBackend::with_dev(cfg, dev, Some(crate::tmem::TitleMemory::new(mem.clone()))).expect("backend");
        // R8G8B8A8_UNORM, 100x32, console linear (layout 1).
        let desc = ResourceDesc { dimension: 3, alignment: 0, width: 100, height: 32, depth_or_array: 1, mips: 1, format: 28, samples: 1, quality: 0, layout: 1, flags: 0 };
        let key = TexKey::Object(1);
        let at = gpu as u64;
        be.tex = Some(Box::new(move |k: &TexKey| Some((TextureInfo::build(*k, desc, Some(at), None, 0)?, None))));
        let img = be.make_linear_in_place(&desc, key).expect("make").expect("bound in place over the GPU-only view");
        assert_eq!(be.tex_in_place.layouts[&img.image], (at, 512, 512 * 32, 100, 32));
        be.images.insert(1, img);
        be.img_slots.insert(1, vec![0]);
        let queued = be.texcheck_inplace_start();
        assert_eq!(queued, ["texcheck in place: 1 images queued for readback, 0 not queued (0 of them: title bytes not one GPU range)"]);
        let lines = (0..1000).map(|_| be.texcheck_inplace_poll()).find(|l| !l.is_empty()).expect("the readback completes");
        assert_eq!(lines, ["texcheck in place: 1 images match the title's bytes, 0 differ"]);
        std::mem::forget(be);
    }
}
