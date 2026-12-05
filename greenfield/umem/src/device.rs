//! Which GPU the code uses when the caller did not name one.
//!
//! VKtory runs on AMD RDNA2+ with RADV (README, "Supported hardware"). That includes integrated
//! APUs: their `deviceType` is `INTEGRATED_GPU`, not `DISCRETE_GPU`, and RADV still offers the
//! sparse binding, capture replay and dma-buf export the title memory needs. Selecting only
//! discrete devices made every umem caller and every native GPU tool fail at startup on a handheld
//! APU with `Setup("no discrete GPU")` even though the driver supports everything asked of it.
//!
//! The driver ID, not the device type, is the capability here: another vendor's discrete GPU is
//! not a supported substitute. Within RADV devices a discrete GPU is preferred on machines that
//! have both, so adding this fallback cannot change the choice on the reference system.

use ash::vk;

use crate::*;

/// The first RADV GPU, a discrete one before an integrated one.
///
/// An explicit `Config::device_index` still overrides this (tests and multi-device setups).
pub fn choose_device(instance: &ash::Instance) -> std::result::Result<vk::PhysicalDevice, Error> {
    let mut found = Vec::new();
    let mut seen = Vec::new();
    // SAFETY: `instance` is valid for the call; the properties structs are only read afterwards.
    for p in unsafe { instance.enumerate_physical_devices() }? {
        // Queried separately: `Properties2` holds a mutable borrow of the chained struct while it is
        // alive, so reading both fields from it in one expression would not compile.
        let driver_id = {
            let mut driver = vk::PhysicalDeviceDriverProperties::default();
            let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
            // SAFETY: `p` came from this instance's enumeration; `props` stays alive through the call.
            unsafe { instance.get_physical_device_properties2(p, &mut props) };
            driver.driver_id
        };
        // SAFETY: `p` came from this instance's enumeration.
        let props = unsafe { instance.get_physical_device_properties(p) };
        seen.push(format!(
            "{} ({:?}, {:?})",
            props.device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default(),
            props.device_type,
            driver_id,
        ));
        if driver_id != vk::DriverId::MESA_RADV { continue; }
        let rank = match props.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 0,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
            // RADV on anything else is not a GPU the project has a memory model for.
            _ => continue,
        };
        found.push((rank, p));
    }
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().next().map(|(_, p)| p).ok_or_else(|| {
        let list = if seen.is_empty() { "none".into() } else { seen.join(", ") };
        Error::Setup(format!("no RADV GPU (found: {list})"))
    })
}

/// Device setup: the instance, the device with the extensions and features title memory and the
/// renderer need, and the queries of what was enabled.
impl Memory {
    pub fn new(cfg: Config) -> Result<Memory> {
        unsafe {
            let entry = ash::Entry::load().map_err(|e| Error::Setup(format!("vulkan loader: {e}")))?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            // full_features (a renderer on this device): the surface extensions too, so it can present.
            let iexts_avail = entry.enumerate_instance_extension_properties(None).unwrap_or_default();
            let ihas = |n: &std::ffi::CStr| iexts_avail.iter().any(|e| e.extension_name_as_c_str().map(|x| x == n).unwrap_or(false));
            let mut iexts = vec![];
            if cfg.full_features {
                for n in [ash::khr::surface::NAME, ash::khr::xcb_surface::NAME] {
                    if ihas(n) { iexts.push(n.as_ptr()); }
                }
            }
            // The bind log names every VA range the device maps (bindlog.rs, VK_EXT_device_address_binding_report).
            let surface = !iexts.is_empty();
            let va_report = bindlog::on() && ihas(ash::ext::debug_utils::NAME);
            if va_report { iexts.push(ash::ext::debug_utils::NAME.as_ptr()); }
            let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app).enabled_extension_names(&iexts), None)?;
            if va_report { bindlog::attach(&entry, &instance); }
            let pdevs = instance.enumerate_physical_devices()?;
            let pdev = match cfg.device_index {
                Some(i) => *pdevs.get(i).ok_or(Error::Setup("no such device".into()))?,
                None => choose_device(&instance)?,
            };
            let avail = instance.enumerate_device_extension_properties(pdev)?;
            let has = |n: &std::ffi::CStr| avail.iter().any(|e| e.extension_name_as_c_str().map(|x| x == n).unwrap_or(false));
            let drv = Driver::of();
            if !has(drv.ext()) { return Err(Error::Setup(format!("missing device extension {:?}", drv.ext()))); }
            // The title windows are sparse buffers that bind the chunks (`window`): the driver
            // must offer their handle type (`Driver::handle`) for that kind of buffer. Deliberately unhandled otherwise
            // (AGENTS.md rule 36): binding exported memory into a buffer without it is invalid.
            {
                let (flags, usage) = window_kind();
                let info = vk::PhysicalDeviceExternalBufferInfo::default().flags(flags).usage(usage)
                    .handle_type(drv.handle());
                let mut props = vk::ExternalBufferProperties::default();
                instance.get_physical_device_external_buffer_properties(pdev, &info, &mut props);
                if !props.external_memory_properties.compatible_handle_types.contains(drv.handle()) {
                    return Err(Error::Setup(format!("the driver offers no {:?} memory for sparse buffers (the title windows): deliberately unhandled", drv.handle())));
                }
            }
            let has_budget = has(ash::ext::memory_budget::NAME);
            let mut exts = vec![drv.ext().as_ptr()];
            if has_budget { exts.push(ash::ext::memory_budget::NAME.as_ptr()); }
            let va_report = va_report && has(ash::ext::device_address_binding_report::NAME);
            if va_report { exts.push(ash::ext::device_address_binding_report::NAME.as_ptr()); }
            let mut vaf = vk::PhysicalDeviceAddressBindingReportFeaturesEXT::default().report_address_binding(va_report);
            let qf = instance.get_physical_device_queue_family_properties(pdev).iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::TRANSFER)
                    || q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .ok_or(Error::Setup("no graphics queue".into()))? as u32;
            let mut sup12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut sup = vk::PhysicalDeviceFeatures2::default().push_next(&mut sup12);
            instance.get_physical_device_features2(pdev, &mut sup);
            let sparse_ok = {
                let f = instance.get_physical_device_features(pdev);
                f.sparse_binding == vk::TRUE && f.sparse_residency_buffer == vk::TRUE
            };
            let capture_replay = sup12.buffer_device_address_capture_replay == vk::TRUE;
            // Timeline semaphores: sparse binds are ordered on the GPU (`binds`).
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().buffer_device_address(true)
                .buffer_device_address_capture_replay(capture_replay).timeline_semaphore(true);
            let prio = [1.0f32];
            let qfs = instance.get_physical_device_queue_family_properties(pdev);
            // Binds go through their own queue (a compute family if there is one),
            // so they never need the caller's queue.
            let bind_qf = qfs.iter().position(|q| q.queue_flags.contains(vk::QueueFlags::SPARSE_BINDING)
                && !q.queue_flags.contains(vk::QueueFlags::GRAPHICS)).map(|i| i as u32);
            let mut qci = vec![vk::DeviceQueueCreateInfo::default().queue_family_index(qf).queue_priorities(&prio)];
            if let Some(b) = bind_qf {
                qci.push(vk::DeviceQueueCreateInfo::default().queue_family_index(b).queue_priorities(&prio));
            }
            let feats = vk::PhysicalDeviceFeatures::default()
                .sparse_binding(sparse_ok).sparse_residency_buffer(sparse_ok);
            let (device, present_wait) = if cfg.full_features {
                let mut g11 = vk::PhysicalDeviceVulkan11Features::default();
                let mut g12 = vk::PhysicalDeviceVulkan12Features::default();
                let mut g13 = vk::PhysicalDeviceVulkan13Features::default();
                let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
                let mut bary = vk::PhysicalDeviceFragmentShaderBarycentricFeaturesKHR::default();
                let mut quad = vk::PhysicalDeviceShaderQuadControlFeaturesKHR::default();
                let mut maxrec = vk::PhysicalDeviceShaderMaximalReconvergenceFeaturesKHR::default();
                let mut rob2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default();
                let mut descbuf = vk::PhysicalDeviceDescriptorBufferFeaturesEXT::default();
                let mut m5 = vk::PhysicalDeviceMaintenance5FeaturesKHR::default();
                let mut minlod = vk::PhysicalDeviceImageViewMinLodFeaturesEXT::default();
                let mut interlock = vk::PhysicalDeviceFragmentShaderInterlockFeaturesEXT::default();
                let mut depth_clip = vk::PhysicalDeviceDepthClipEnableFeaturesEXT::default();
                let mut bias = vk::PhysicalDeviceDepthBiasControlFeaturesEXT::default();
                let mut border = vk::PhysicalDeviceCustomBorderColorFeaturesEXT::default();
                let mut image64 = vk::PhysicalDeviceShaderImageAtomicInt64FeaturesEXT::default();
                let mut deriv = vk::PhysicalDeviceComputeShaderDerivativesFeaturesNV::default();
                let mut fault = vk::PhysicalDeviceFaultFeaturesEXT::default();
                let mut exts = exts.clone();
                let mut g2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut g11).push_next(&mut g12).push_next(&mut g13);
                if has(ash::ext::mesh_shader::NAME) { exts.push(ash::ext::mesh_shader::NAME.as_ptr()); }
                // A fixed-point depth bias unit on a float depth format (vkback `pipejob::depth_bias`, `Dev::from_umem`).
                if has(ash::ext::depth_bias_control::NAME) { exts.push(ash::ext::depth_bias_control::NAME.as_ptr()); g2 = g2.push_next(&mut bias); }
                if has(ash::khr::fragment_shader_barycentric::NAME) { exts.push(ash::khr::fragment_shader_barycentric::NAME.as_ptr()); g2 = g2.push_next(&mut bary); }
                if has(ash::khr::shader_quad_control::NAME) { exts.push(ash::khr::shader_quad_control::NAME.as_ptr()); g2 = g2.push_next(&mut quad); }
                if has(ash::khr::shader_maximal_reconvergence::NAME) { exts.push(ash::khr::shader_maximal_reconvergence::NAME.as_ptr()); g2 = g2.push_next(&mut maxrec); }
                if has(ash::khr::swapchain::NAME) && surface { exts.push(ash::khr::swapchain::NAME.as_ptr()); }
                // Present ids and waits (vkback present.rs): when a frame reached the display, for the
                // display-interval trace (VKB_LAT). Both or neither: a wait needs the id.
                let mut pid = vk::PhysicalDevicePresentIdFeaturesKHR::default();
                let mut pwait = vk::PhysicalDevicePresentWaitFeaturesKHR::default();
                let want_pw = surface && has(ash::khr::swapchain::NAME) && has(ash::khr::present_id::NAME) && has(ash::khr::present_wait::NAME);
                if want_pw {
                    exts.push(ash::khr::present_id::NAME.as_ptr());
                    exts.push(ash::khr::present_wait::NAME.as_ptr());
                    g2 = g2.push_next(&mut pid).push_next(&mut pwait);
                }
                if has(ash::ext::descriptor_buffer::NAME) { exts.push(ash::ext::descriptor_buffer::NAME.as_ptr()); g2 = g2.push_next(&mut descbuf); }
                if has(ash::ext::robustness2::NAME) { exts.push(ash::ext::robustness2::NAME.as_ptr()); g2 = g2.push_next(&mut rob2); }
                // Sized index buffer binds (vkCmdBindIndexBuffer2KHR), as vkd3d-proton requires it (device.c:2653):
                // without a size an index view reads on to its buffer object's end (spans review #6).
                if has(ash::khr::maintenance5::NAME) { exts.push(ash::khr::maintenance5::NAME.as_ptr()); g2 = g2.push_next(&mut m5); }
                // ResourceMinLODClamp of texture SRVs (VkImageViewMinLodCreateInfoEXT), as vkd3d-proton maps it
                // (resource.c vkd3d_setup_texture_view): streamed textures clamp sampling above levels not loaded yet.
                if has(ash::ext::image_view_min_lod::NAME) { exts.push(ash::ext::image_view_min_lod::NAME.as_ptr()); g2 = g2.push_next(&mut minlod); }
                // Fragment shader interlock: rasterizer ordered views (victory-shader 389db9ef makes the console's
                // ordered sections into them, the hair cards), as vkd3d-proton enables it (device.c:133, 1587) and
                // reports ROVs with pixel and sample interlock (device.c:9306).
                if has(ash::ext::fragment_shader_interlock::NAME) { exts.push(ash::ext::fragment_shader_interlock::NAME.as_ptr()); g2 = g2.push_next(&mut interlock); }
                // Conservative rasterization (D3D12 ConservativeRaster), as vkd3d-proton enables it (device.c:112) and
                // applies it per pipeline (state.c:3757-3770). No feature struct.
                if has(ash::ext::conservative_rasterization::NAME) { exts.push(ash::ext::conservative_rasterization::NAME.as_ptr()); }
                // Depth clip apart from depth clamp (D3D12 DepthClipEnable; D3D always clamps), as vkd3d-proton
                // enables it (device.c) and applies it per pipeline (state.c:3772-3782).
                if has(ash::ext::depth_clip_enable::NAME) { exts.push(ash::ext::depth_clip_enable::NAME.as_ptr()); g2 = g2.push_next(&mut depth_clip); }
                // Border colours other than the three standard ones (heap samplers' BorderColor), as vkd3d-proton
                // (resource.c:8505-8540, without format).
                if has(ash::ext::custom_border_color::NAME) { exts.push(ash::ext::custom_border_color::NAME.as_ptr()); g2 = g2.push_next(&mut border); }
                // 64-bit atomics on image storage: translated programs use them (VUID-RuntimeSpirv-None-06288).
                if has(ash::ext::shader_image_atomic_int64::NAME) { exts.push(ash::ext::shader_image_atomic_int64::NAME.as_ptr()); g2 = g2.push_next(&mut image64); }
                // Compute shader derivatives (OpDPdx/OpDPdy and the group variants in the title's compute
                // and mesh programs): VUID-VkShaderModuleCreateInfo-pCode-08740/-08742 and
                // RuntimeSpirv-meshAndTaskShaderDerivatives-10153 without the KHR feature.
                if has(KHR_COMPUTE_SHADER_DERIVATIVES) { exts.push(KHR_COMPUTE_SHADER_DERIVATIVES.as_ptr()); g2 = g2.push_next(&mut deriv); }
                // The driver's account of a lost device (fault.rs).
                if has(ash::ext::device_fault::NAME) { exts.push(ash::ext::device_fault::NAME.as_ptr()); g2 = g2.push_next(&mut fault); }
                // Every queried feature stays on, robustBufferAccess included: robustBufferAccess2 requires it
                // (VUID-VkPhysicalDeviceRobustness2FeaturesEXT-robustBufferAccess2-04000), and vkd3d-proton
                // enables both (device.c:2625 requires robustness2; it never turns robustBufferAccess off).
                // Device memory by owner (UMEM_MEMREPORT=1, diagnostics; memreport.rs): full_features devices only.
                let report = memreport::enabled() && has(ash::ext::device_memory_report::NAME) && {
                    let mut f = vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default();
                    instance.get_physical_device_features2(pdev, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut f));
                    f.device_memory_report == vk::TRUE
                };
                let mut report_f = vk::PhysicalDeviceDeviceMemoryReportFeaturesEXT::default();
                if report { exts.push(ash::ext::device_memory_report::NAME.as_ptr()); g2 = g2.push_next(&mut report_f); }
                instance.get_physical_device_features2(pdev, &mut g2);
                // primitiveFragmentShadingRateMeshShader cannot be enabled without primitiveFragmentShadingRate
                // (VUID-...meshShader-07033); no translated program writes a per-primitive shading rate. Queried
                // on its own and chained after the main query, so that query cannot set the bit again.
                if has(ash::ext::mesh_shader::NAME) {
                    instance.get_physical_device_features2(pdev, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut mesh));
                    mesh.primitive_fragment_shading_rate_mesh_shader = vk::FALSE;
                    g2 = g2.push_next(&mut mesh);
                }
                let mut report_ci = vk::DeviceDeviceMemoryReportCreateInfoEXT::default().pfn_user_callback(Some(memreport::callback));
                let mut dci = vk::DeviceCreateInfo::default().queue_create_infos(&qci).enabled_extension_names(&exts).push_next(&mut g2);
                if va_report { dci = dci.push_next(&mut vaf); }
                if report { dci = dci.push_next(&mut report_ci); }
                let device = instance.create_device(pdev, &dci, None)?;
                (device, want_pw && pid.present_id == vk::TRUE && pwait.present_wait == vk::TRUE)
            } else {
                let mut dci = vk::DeviceCreateInfo::default()
                    .enabled_features(&feats).queue_create_infos(&qci).enabled_extension_names(&exts).push_next(&mut f12);
                if va_report { dci = dci.push_next(&mut vaf); }
                (instance.create_device(pdev, &dci, None)?, false)
            };
            let fdx = ash::khr::external_memory_fd::Device::new(&instance, &device);

            if !(sparse_ok && capture_replay) {
                return Err(Error::Setup("umem needs sparse binding + capture replay (the title windows)".into()));
            }
            let sparse_queue = match bind_qf {
                Some(b) => device.get_device_queue(b, 0),
                None => return Err(Error::Setup("no queue family for sparse binds".into())),
            };
            let order = binds::Order::new(&device)?;
            let mp = instance.get_physical_device_memory_properties(pdev);
            type F = vk::MemoryPropertyFlags;
            let find = |want: F, not: F| (0..mp.memory_type_count).find(|&i| {
                let f = mp.memory_types[i as usize].property_flags;
                f.contains(want) && !f.intersects(not)
            });
            let types = [
                find(F::DEVICE_LOCAL | F::HOST_VISIBLE | F::HOST_COHERENT, F::HOST_CACHED),
                find(F::HOST_VISIBLE | F::HOST_COHERENT | F::HOST_CACHED, F::DEVICE_LOCAL),
                find(F::HOST_VISIBLE | F::HOST_COHERENT, F::DEVICE_LOCAL | F::HOST_CACHED),
            ];
            let heaps = types.map(|t| t.map(|t| mp.memory_types[t as usize].heap_index).unwrap_or(0));
            let mut p11 = vk::PhysicalDeviceMaintenance3Properties::default();
            let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut p11);
            instance.get_physical_device_properties2(pdev, &mut p2);
            let max_bo = cfg.max_bo.min(p11.max_memory_allocation_size) / PAGE * PAGE;
            Ok(Memory {
                cfg, drv, _entry: entry, instance, pdev, device, fdx, queue_family: qf, has_budget, capture_replay, present_wait, sparse_queue, order, device_bias: 0.into(),
                types, heaps, max_bo, lookup: Lookup::new(), state: Mutex::new(State::new()), idle: Condvar::new(),
                held: Default::default(), used: Default::default(),
            })
        }
    }

    pub fn device(&self) -> &ash::Device { &self.device }
    pub fn instance(&self) -> &ash::Instance { &self.instance }
    pub fn queue_family(&self) -> u32 { self.queue_family }
    /// `device address = title address + device_bias()` for every mapped byte (0 until the first window is made).
    pub fn device_bias(&self) -> u64 {
        self.device_bias.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn has_capture_replay(&self) -> bool { self.capture_replay }
    /// VK_KHR_present_id and VK_KHR_present_wait are enabled (vkback's display-interval trace).
    pub fn has_present_wait(&self) -> bool { self.present_wait }
    /// The device address asked for title address 0.
    pub fn bias_request(&self) -> u64 { self.drv.bias }
    /// The chunks' external memory handle type (an image bound over a chunk declares it too).
    pub fn chunk_handle(&self) -> vk::ExternalMemoryHandleTypeFlags { self.drv.handle() }
    /// The kind a request for `kind` is placed in.
    pub fn placed(&self, kind: Kind) -> Kind { self.drv.placed(kind) }
    /// VK_EXT_conservative_rasterization enabled (full_features and offered: no feature struct).
    pub fn has_conservative(&self) -> bool {
        self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::conservative_rasterization::NAME)))
    }
    /// VK_EXT_image_view_min_lod enabled with its `minLod` feature (full_features, offered and supported).
    pub fn has_min_lod(&self) -> bool {
        let offered = self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::image_view_min_lod::NAME)));
        offered && {
            let mut f = vk::PhysicalDeviceImageViewMinLodFeaturesEXT::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f);
            unsafe { self.instance.get_physical_device_features2(self.pdev, &mut f2) };
            f.min_lod == vk::TRUE
        }
    }

    /// VK_EXT_depth_clip_enable enabled with its `depthClipEnable` feature (full_features, offered and supported).
    pub fn has_depth_clip_enable(&self) -> bool {
        let offered = self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::depth_clip_enable::NAME)));
        offered && {
            let mut f = vk::PhysicalDeviceDepthClipEnableFeaturesEXT::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f);
            unsafe { self.instance.get_physical_device_features2(self.pdev, &mut f2) };
            f.depth_clip_enable == vk::TRUE
        }
    }

    /// VK_EXT_custom_border_color enabled with customBorderColors and customBorderColorWithoutFormat.
    pub fn has_custom_border_color(&self) -> bool {
        let offered = self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::custom_border_color::NAME)));
        offered && {
            let mut f = vk::PhysicalDeviceCustomBorderColorFeaturesEXT::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f);
            unsafe { self.instance.get_physical_device_features2(self.pdev, &mut f2) };
            f.custom_border_colors == vk::TRUE && f.custom_border_color_without_format == vk::TRUE
        }
    }

    /// VK_EXT_mesh_shader's `meshShaderQueries` feature (full_features, offered and supported).
    pub fn has_mesh_queries(&self) -> bool {
        let offered = self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::ext::mesh_shader::NAME)));
        offered && {
            let mut f = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f);
            unsafe { self.instance.get_physical_device_features2(self.pdev, &mut f2) };
            f.mesh_shader_queries == vk::TRUE
        }
    }

    /// VK_KHR_maintenance5 enabled on the device (full_features and offered by it).
    pub fn has_maintenance5(&self) -> bool {
        self.cfg.full_features && unsafe { self.instance.enumerate_device_extension_properties(self.pdev) }
            .is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(ash::khr::maintenance5::NAME)))
    }
    pub fn physical_device(&self) -> vk::PhysicalDevice { self.pdev }
    pub fn memory_type(&self, k: Kind) -> Option<u32> { self.types[k.index()] }
    pub fn has_kind(&self, k: Kind) -> bool { self.types[k.index()].is_some() }
}
