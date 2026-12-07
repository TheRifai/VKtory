//! Test 3 of reviews/fable-residency-plan-20261204.md: scalar loads from holes of umem's always-bound
//! title window read 0 and do not lose the device. The probe that measured the change never read the
//! windows on the GPU; this is the proof it lacked, run before any game run.
//!
//! A compute program (shaders/holeread.comp) loads at constant offsets, which RADV compiles to scalar
//! (SMEM) loads: from a uniform-buffer descriptor and a read-only storage-buffer descriptor placed in
//! window 0, and from a device address in push constants. Once on a page never bound, once on a page
//! that was mapped, written and unviewed.
//!
//! Only with `UMEM_SPARSE_DUMMY=1` (the default). Never write the negative control (no residency flag
//! and no dummy): a scalar load from a page left on PRT hangs the GPU.
//! `cargo test -p vkback --test scalar_hole_read -- --ignored --nocapture`.
use ash::vk;

const SPV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/holeread.spv"));

/// The program's four result words: UBO, SSBO, address, and the "ran" mark.
fn run(mem: &umem::Memory, window: vk::Buffer, window_da: u64, at: u64) -> [u32; 4] {
    let d = mem.device();
    // SAFETY: objects of this function only, destroyed before it returns; the fence wait comes first.
    // The window and the umem queue are used as every reader does (umem `queue_submit`: after the binds).
    unsafe {
        let code: Vec<u32> = SPV.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let module = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).unwrap();
        let b = |n: u32, t: vk::DescriptorType| vk::DescriptorSetLayoutBinding::default().binding(n).descriptor_type(t).descriptor_count(1).stage_flags(vk::ShaderStageFlags::COMPUTE);
        let binds = [b(0, vk::DescriptorType::UNIFORM_BUFFER), b(1, vk::DescriptorType::STORAGE_BUFFER), b(2, vk::DescriptorType::STORAGE_BUFFER)];
        let sl = d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&binds), None).unwrap();
        let pr = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).size(8)];
        let sls = [sl];
        let pl = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sls).push_constant_ranges(&pr), None).unwrap();
        let ci = vk::ComputePipelineCreateInfo::default().stage(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main")).layout(pl);
        let pipe = d.create_compute_pipelines(vk::PipelineCache::null(), &[ci], None).unwrap()[0];
        // The result buffer: host-visible.
        let ob = d.create_buffer(&vk::BufferCreateInfo::default().size(16).usage(vk::BufferUsageFlags::STORAGE_BUFFER), None).unwrap();
        let req = d.get_buffer_memory_requirements(ob);
        let mp = mem.instance().get_physical_device_memory_properties(mem.physical_device());
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let ty = (0..mp.memory_type_count).find(|&i| req.memory_type_bits & (1 << i) != 0 && mp.memory_types[i as usize].property_flags.contains(host)).unwrap();
        let om = d.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None).unwrap();
        d.bind_buffer_memory(ob, om, 0).unwrap();
        let ptr = d.map_memory(om, 0, 16, vk::MemoryMapFlags::empty()).unwrap() as *mut u32;
        for i in 0..4 { ptr.add(i).write_volatile(0xFFFF_FFFF); }
        let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: 1 }, vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 2 }];
        let dp = d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None).unwrap();
        let set = d.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(dp).set_layouts(&sls)).unwrap()[0];
        let ub = [vk::DescriptorBufferInfo { buffer: window, offset: at, range: 256 }];
        let sb = [vk::DescriptorBufferInfo { buffer: window, offset: at, range: 64 << 10 }];
        let obi = [vk::DescriptorBufferInfo { buffer: ob, offset: 0, range: 16 }];
        fn w(set: vk::DescriptorSet, n: u32, t: vk::DescriptorType, i: &[vk::DescriptorBufferInfo]) -> vk::WriteDescriptorSet<'_> {
            vk::WriteDescriptorSet::default().dst_set(set).dst_binding(n).descriptor_type(t).buffer_info(i)
        }
        let writes = [w(set, 0, vk::DescriptorType::UNIFORM_BUFFER, &ub), w(set, 1, vk::DescriptorType::STORAGE_BUFFER, &sb), w(set, 2, vk::DescriptorType::STORAGE_BUFFER, &obi)];
        d.update_descriptor_sets(&writes, &[]);
        let pool = d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(mem.queue_family()), None).unwrap();
        let cb = d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1)).unwrap()[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).unwrap();
        d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, pipe);
        d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, pl, 0, &[set], &[]);
        d.cmd_push_constants(cb, pl, vk::ShaderStageFlags::COMPUTE, 0, &(window_da + at).to_le_bytes());
        d.cmd_dispatch(cb, 1, 1, 1);
        let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::SHADER_WRITE).dst_access_mask(vk::AccessFlags::HOST_READ);
        d.cmd_pipeline_barrier(cb, vk::PipelineStageFlags::COMPUTE_SHADER, vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[mb], &[], &[]);
        d.end_command_buffer(cb).unwrap();
        let fence = d.create_fence(&vk::FenceCreateInfo::default(), None).unwrap();
        let queue = d.get_device_queue(mem.queue_family(), 0);
        mem.queue_submit(queue, &[cb], None, fence).unwrap();
        let waited = d.wait_for_fences(&[fence], true, 10_000_000_000);
        assert_eq!(waited, Ok(()), "the program did not finish (device lost?)");
        let out = [0, 1, 2, 3].map(|i| ptr.add(i).read_volatile());
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
        d.destroy_descriptor_pool(dp, None);
        d.unmap_memory(om);
        d.destroy_buffer(ob, None);
        d.free_memory(om, None);
        d.destroy_pipeline(pipe, None);
        d.destroy_pipeline_layout(pl, None);
        d.destroy_descriptor_set_layout(sl, None);
        d.destroy_shader_module(module, None);
        out
    }
}

#[test]
#[ignore = "needs the GPU (umem device)"]
fn scalar_loads_from_holes_of_an_always_bound_window_read_zero() {
    let mem = umem::Memory::new(umem::Config { chunk_size: 16 << 20, ..Default::default() }).expect("umem");
    if mem.zero_dummy().is_none() {
        // The residency arm: not this test's question, and the windows' holes are on PRT there.
        println!("UMEM_SPARSE_DUMMY=0: skipped");
        return;
    }
    let (window, da) = mem.title_window().expect("title window");
    const RAN: u32 = 0x600D_F00D;
    // A page of window 0 nothing was ever bound to.
    let hole = 0x11_0000_0000u64 + 0x0765_0000;
    assert_eq!(run(&mem, window, da, hole), [0, 0, 0, RAN], "never bound");
    // A page mapped, written, read, then unviewed.
    let at = (0x18_0000_0000usize..1 << umem::TITLE_ADDRESS_BITS).step_by(0x1000_0000).find_map(|a| umem::reserve(Some(a), 64 << 10).ok()).expect("a free title range");
    let b = mem.commit(umem::Kind::GttCached, at, 64 << 10).unwrap();
    // SAFETY: committed above, 64 KiB, mapped read-write for the CPU.
    unsafe { std::slice::from_raw_parts_mut(at as *mut u32, 16 << 10).fill(0x5A5A_5A5A) };
    assert_eq!(run(&mem, window, da, at as u64), [0x5A5A_5A5A, 0x5A5A_5A5A, 0x5A5A_5A5A, RAN], "mapped and written");
    mem.decommit(&b).unwrap();
    assert_eq!(run(&mem, window, da, at as u64), [0, 0, 0, RAN], "unviewed");
    assert!(mem.wait_binds(5_000_000_000));
}
