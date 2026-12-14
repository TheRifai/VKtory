//! Vulkan instance/device with every feature RADV offers (the title's shaders
//! need bindless arrays, BDA, the memory model, typed UAV access).
use ash::{Device, Entry, Instance, vk};

pub struct Dev {
    pub entry: Entry,
    pub instance: Instance,
    pub phys: vk::PhysicalDevice,
    pub dev: Device,
    pub queue: vk::Queue,
    pub family: u32,
    pub mem: vk::PhysicalDeviceMemoryProperties,
    pub pool: vk::CommandPool,
    pub name: String,
    /// The device's limits (buffer view ranges and offset alignments: `VulkanBackend::view_range`).
    pub limits: vk::PhysicalDeviceLimits,
    /// VK_KHR_maintenance5 when the device has it enabled: index buffers are bound with their size.
    pub m5: Option<ash::khr::maintenance5::Device>,
    /// VK_EXT_image_view_min_lod's `minLod` is enabled: views carry ResourceMinLODClamp (`view_for`).
    pub min_lod: bool,
    /// The `depthBounds` feature (enabled with every other feature the device offers).
    pub depth_bounds: bool,
    /// VK_EXT_mesh_shader's `meshShaderQueries` (off on RADV): the diagnostics query pool leaves out
    /// the mesh/task statistics bits when it is false.
    pub mesh_queries: bool,
    /// VK_EXT_conservative_rasterization is enabled (umem's device; the replay tools' own device has
    /// it off): pipelines with ConservativeRaster get it (`pipestate::host_state`, `pipejob::make_gfx`).
    pub conservative: bool,
    /// VK_EXT_custom_border_color is enabled with customBorderColorWithoutFormat (umem's device): heap
    /// samplers with other border colours get them (`viewdesc::border_color`).
    pub custom_border: bool,
    /// VK_KHR_present_id + VK_KHR_present_wait are enabled (umem's device): the presenter learns when each
    /// frame reached the display (`present::shown`, the display-interval trace).
    pub present_wait: bool,
    /// VK_EXT_mutable_descriptor_type is enabled (`layout::make`'s one-array-per-family bindings need
    /// it; `Dev::from_umem`'s device is umem's `full_features`, which enables every offered extension).
    pub mutable: bool,
    /// The memory layer that owns the device (keeps it alive).
    pub keep: Option<std::sync::Arc<umem::Memory>>,
    /// One sampler per distinct description, kept to the device's end (`layout::sampler`).
    pub samplers: std::sync::Mutex<std::collections::HashMap<String, vk::Sampler>>,
}

pub struct Buf {
    pub buf: vk::Buffer,
    pub mem: vk::DeviceMemory,
    pub ptr: *mut u8,
    pub size: u64,
    pub addr: u64,
}

/// The oldest Mesa whose RADV has neither of two known driver bugs this code can reach (vkd3d-proton's
/// workaround table, `libs/vkd3d/device_workarounds.c`, which works around both on older RADV):
/// - before 26.2, a NULL page read through a scalar (SMEM) load hangs the GPU on a bogus page fault
///   instead of returning 0; umem's sparse title windows leave unmapped pages bound to nothing;
/// - before 26.3.1, coherent images were not handled right in the Vulkan memory model
///   (MakeTexelVisible), which the translated shaders use.
///
/// A warning, not a stop: neither bug shows in every run, and an older driver still runs.
const MESA_MINIMUM: (u32, u32, u32) = (26, 3, 1);

/// The start-up warning for a RADV older than [`MESA_MINIMUM`]; `None` for a recent one or another
/// driver. `version` is `driverVersion`: Mesa puts its own release there as VK_MAKE_VERSION(major,
/// minor, patch), and a development build as just below the release it leads to (`vk_get_driver_version`,
/// `src/vulkan/util/vk_util.c`: 26.3.0-devel reads as 26.2.99).
fn old_mesa(driver: vk::DriverId, version: u32, info: &str) -> Option<String> {
    let v = (version >> 22, (version >> 12) & 0x3ff, version & 0xfff);
    let (a, b, c) = MESA_MINIMUM;
    (driver == vk::DriverId::MESA_RADV && v < MESA_MINIMUM).then(|| {
        format!(
            "vkback: warning: RADV {}.{}.{} ({info}) is older than Mesa {a}.{b}.{c}, the oldest without two known driver bugs: \
             a GPU hang when a scalar load reads an unbound sparse page (fixed in 26.2), and coherent images mishandled in the \
             Vulkan memory model (fixed in 26.3.1). Hangs or stale texels in a run on this driver may be the driver's.",
            v.0, v.1, v.2
        )
    })
}

/// Whether `phys` is driven by RADV (build ahead's marks rely on what RADV hashes, premake.rs).
pub(crate) fn is_radv(instance: &Instance, phys: vk::PhysicalDevice) -> bool {
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    unsafe { instance.get_physical_device_properties2(phys, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut driver)) };
    driver.driver_id == vk::DriverId::MESA_RADV
}

/// Logs [`old_mesa`]'s warning for the device `phys` (once, where the device is set up).
fn warn_old_mesa(instance: &Instance, phys: vk::PhysicalDevice) {
    let mut driver = vk::PhysicalDeviceDriverProperties::default();
    // Read before `driver`: `Properties2` holds a mutable borrow of the chained struct while it is alive.
    let version = {
        let mut props = vk::PhysicalDeviceProperties2::default().push_next(&mut driver);
        // SAFETY: `phys` is a physical device of `instance`; `props` and its chain live through the call.
        unsafe { instance.get_physical_device_properties2(phys, &mut props) };
        props.properties.driver_version
    };
    let info = driver.driver_info_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
    if let Some(w) = old_mesa(driver.driver_id, version, &info) {
        eprintln!("{w}");
    }
}

/// Whether the physical device offers the extension `name`.
fn has_ext(instance: &Instance, phys: vk::PhysicalDevice, name: &std::ffi::CStr) -> bool {
    unsafe { instance.enumerate_device_extension_properties(phys) }.is_ok_and(|v| v.iter().any(|e| e.extension_name_as_c_str() == Ok(name)))
}

impl Dev {
    pub fn new() -> Result<Dev, String> {
        let e = |x: vk::Result| format!("vulkan: {x}");
        unsafe {
            let entry = Entry::load().map_err(|e| e.to_string())?;
            let app = vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 3, 0));
            let instance = entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).map_err(e)?;
            let phys = umem::choose_device(&instance).map_err(|e| e.to_string())?;
            warn_old_mesa(&instance, phys);
            let props = instance.get_physical_device_properties(phys);
            let name = props.device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
            crate::pipejob::LANES.store(crate::shader::Host::of(&instance, phys)?.lanes, std::sync::atomic::Ordering::Relaxed);
            let family = instance
                .get_physical_device_queue_family_properties(phys)
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER))
                .ok_or("no queue family")? as u32;
            let mut f11 = vk::PhysicalDeviceVulkan11Features::default();
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut dbf = vk::PhysicalDeviceDescriptorBufferFeaturesEXT::default();
            let mut rob2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default();
            let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut m5f = vk::PhysicalDeviceMaintenance5FeaturesKHR::default();
            let mut deriv = vk::PhysicalDeviceComputeShaderDerivativesFeaturesNV::default();
            // Pipeline statistics and the compiled code of a pipeline (the offline cost tool, vk-xlcost):
            // RADV only keeps them for pipelines made with the capture flags, so the other tools pay nothing.
            let mut pexf = vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR::default();
            // Mutable descriptor types (one array per family instead of one per type, layout.rs);
            // the layout fails loudly without it.
            let mut mutf = vk::PhysicalDeviceMutableDescriptorTypeFeaturesEXT::default();
            let has_pex = has_ext(&instance, phys, ash::khr::pipeline_executable_properties::NAME);
            let has_m5 = has_ext(&instance, phys, ash::khr::maintenance5::NAME);
            let has_deriv = has_ext(&instance, phys, umem::KHR_COMPUTE_SHADER_DERIVATIVES);
            let has_mut = has_ext(&instance, phys, ash::ext::mutable_descriptor_type::NAME);
            let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13).push_next(&mut dbf).push_next(&mut rob2);
            if has_m5 {
                f2 = f2.push_next(&mut m5f);
            }
            if has_pex {
                f2 = f2.push_next(&mut pexf);
            }
            if has_deriv {
                f2 = f2.push_next(&mut deriv);
            }
            if has_mut {
                f2 = f2.push_next(&mut mutf);
            }
            instance.get_physical_device_features2(phys, &mut f2);
            // RADV reports primitiveFragmentShadingRateMeshShader on, but enabling it without
            // primitiveFragmentShadingRate is invalid (VUID-...meshShader-07033). No translated program
            // writes a per-primitive shading rate, so the dependent bit is cleared rather than enabling
            // the whole fragment-shading-rate family. Queried on its own and chained after the main
            // query, so the main query cannot set the bit again.
            instance.get_physical_device_features2(phys, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut mesh));
            mesh.primitive_fragment_shading_rate_mesh_shader = vk::FALSE;
            f2 = f2.push_next(&mut mesh);
            // Kept on: robustBufferAccess2 requires it (as umem's full_features device, which notes why).
            let prio = [1.0f32];
            let q = [vk::DeviceQueueCreateInfo::default().queue_family_index(family).queue_priorities(&prio)];
            let mut exts = vec![ash::ext::descriptor_buffer::NAME.as_ptr(), ash::ext::robustness2::NAME.as_ptr(), ash::ext::mesh_shader::NAME.as_ptr()];
            if has_m5 {
                exts.push(ash::khr::maintenance5::NAME.as_ptr());
            }
            if has_pex {
                exts.push(ash::khr::pipeline_executable_properties::NAME.as_ptr());
            }
            if has_deriv {
                exts.push(umem::KHR_COMPUTE_SHADER_DERIVATIVES.as_ptr());
            }
            if has_mut {
                exts.push(ash::ext::mutable_descriptor_type::NAME.as_ptr());
            }
            let ci = vk::DeviceCreateInfo::default().queue_create_infos(&q).enabled_extension_names(&exts).push_next(&mut f2);
            let dev = instance.create_device(phys, &ci, None).map_err(e)?;
            let queue = dev.get_device_queue(family, 0);
            let pool = dev
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(e)?;
            let mem = instance.get_physical_device_memory_properties(phys);
            let limits = props.limits;
            let m5 = has_m5.then(|| ash::khr::maintenance5::Device::new(&instance, &dev));
            let depth_bounds = instance.get_physical_device_features(phys).depth_bounds == vk::TRUE;
            Ok(Dev { entry, instance, phys, dev, queue, family, mem, pool, name, limits, m5, min_lod: false, depth_bounds, conservative: false, custom_border: false, present_wait: false, mesh_queries: mesh.mesh_shader_queries == vk::TRUE, mutable: has_mut && mutf.mutable_descriptor_type == vk::TRUE, keep: None, samplers: Default::default() })
        }
    }

    /// Shares umem's instance and device (created with `full_features`).
    pub fn from_umem(m: std::sync::Arc<umem::Memory>) -> Result<Dev, String> {
        let e = |x: vk::Result| format!("vulkan: {x}");
        unsafe {
            let entry = Entry::load().map_err(|e| e.to_string())?;
            let instance = m.instance().clone();
            let dev = m.device().clone();
            let phys = m.physical_device();
            let family = m.queue_family();
            warn_old_mesa(&instance, phys);
            let name = instance.get_physical_device_properties(phys).device_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
            crate::pipejob::LANES.store(crate::shader::Host::of(&instance, phys)?.lanes, std::sync::atomic::Ordering::Relaxed);
            let queue = dev.get_device_queue(family, 0);
            let pool = dev
                .create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER), None)
                .map_err(e)?;
            let mem = instance.get_physical_device_memory_properties(phys);
            let limits = instance.get_physical_device_properties(phys).limits;
            let m5 = m.has_maintenance5().then(|| ash::khr::maintenance5::Device::new(&instance, &dev));
            let min_lod = m.has_min_lod();
            let conservative = m.has_conservative();
            let custom_border = m.has_custom_border_color();
            let present_wait = m.has_present_wait();
            crate::pipejob::DEPTH_CLIP_EXT.store(m.has_depth_clip_enable(), std::sync::atomic::Ordering::Relaxed);
            let d16s8 = instance.get_physical_device_format_properties(phys, vk::Format::D16_UNORM_S8_UINT).optimal_tiling_features;
            // VKB_NO_D16S8=1: the stand-in also where the device has the format, so the reference card can
            // run it (rule 38). Owner: vkback fmt.rs; kept while a supported device lacks the format.
            let asked = match std::env::var("VKB_NO_D16S8").as_deref() {
                Ok("1") => true,
                Ok("0") | Err(std::env::VarError::NotPresent) => false,
                v => return Err(format!("VKB_NO_D16S8 is 0 or 1, not {v:?}")),
            };
            if !d16s8.contains(vk::FormatFeatureFlags::DEPTH_STENCIL_ATTACHMENT) || asked {
                // umem's device has every feature of the extension the driver offers.
                let mut bias = vk::PhysicalDeviceDepthBiasControlFeaturesEXT::default();
                instance.get_physical_device_features2(phys, &mut vk::PhysicalDeviceFeatures2::default().push_next(&mut bias));
                if !has_ext(&instance, phys, ash::ext::depth_bias_control::NAME) || bias.least_representable_value_force_unorm_representation != vk::TRUE || bias.depth_bias_exact != vk::TRUE {
                    return Err("no D16_UNORM_S8_UINT and no exact fixed-point depth bias (VK_EXT_depth_bias_control) for its stand-in: deliberately unhandled".into());
                }
                eprintln!("vkback: D32_SFLOAT_S8_UINT stands in for D16_UNORM_S8_UINT");
                crate::fmt::D16S8_AS_D32.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let depth_bounds = instance.get_physical_device_features(phys).depth_bounds == vk::TRUE;
            Ok(Dev { entry, instance, phys, dev, queue, family, mem, pool, name, limits, m5, min_lod, depth_bounds, conservative, custom_border, present_wait, mesh_queries: m.has_mesh_queries(), mutable: m.has_mutable(), keep: Some(m), samplers: Default::default() })
        }
    }

    pub fn find_mem(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mem.memory_type_count).find(|&i| bits & (1 << i) != 0 && self.mem.memory_types[i as usize].property_flags.contains(want))
    }

    pub fn alloc(&self, req: vk::MemoryRequirements, want: vk::MemoryPropertyFlags, bda: bool) -> Result<vk::DeviceMemory, String> {
        let ty = self.find_mem(req.memory_type_bits, want).ok_or("no memory type")?;
        let mut fl = vk::MemoryAllocateFlagsInfo::default().flags(vk::MemoryAllocateFlags::DEVICE_ADDRESS);
        let mut ai = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty);
        if bda {
            ai = ai.push_next(&mut fl);
        }
        unsafe { self.dev.allocate_memory(&ai, None).map_err(|e| format!("allocate_memory {} B: {e}", req.size)) }
    }

    /// A buffer; `host` = mapped and host visible (staging/readback), else device local.
    #[track_caller]
    pub fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, host: bool) -> Result<Buf, String> {
        unsafe {
            let usage = usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
            let buf = self.dev.create_buffer(&vk::BufferCreateInfo::default().size(size.max(4)).usage(usage), None).map_err(|e| e.to_string())?;
            let req = self.dev.get_buffer_memory_requirements(buf);
            let want = if host {
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
            } else {
                vk::MemoryPropertyFlags::DEVICE_LOCAL
            };
            let _tag = { let loc = std::panic::Location::caller(); umem::memreport::enabled().then(|| umem::memreport::tag_default(umem::memreport::at(loc, if host { "vkback buffer host" } else { "vkback buffer device" }))) };
            // On a failure the buffer (and its memory) go, not leak (fable-exact-buffer-point1-20261208 change 6).
            let mem = self.alloc(req, want, true).inspect_err(|_| self.dev.destroy_buffer(buf, None))?;
            if let Err(e) = self.dev.bind_buffer_memory(buf, mem, 0) {
                self.dev.destroy_buffer(buf, None);
                self.dev.free_memory(mem, None);
                return Err(e.to_string());
            }
            let ptr = if host { self.dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| e.to_string())? as *mut u8 } else { std::ptr::null_mut() };
            let addr = self.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buf));
            Ok(Buf { buf, mem, ptr, size, addr })
        }
    }

    /// A mapped readback buffer in host-cached memory where the device has it (CPU reads at memory
    /// speed; the plain `buffer(.., true)` takes the first host-visible type, write-combined on RADV,
    /// whose reads are uncached), else as `buffer(.., true)`.
    #[track_caller]
    pub fn buffer_readback(&self, size: u64, usage: vk::BufferUsageFlags) -> Result<Buf, String> {
        unsafe {
            let usage = usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
            let buf = self.dev.create_buffer(&vk::BufferCreateInfo::default().size(size.max(4)).usage(usage), None).map_err(|e| e.to_string())?;
            let req = self.dev.get_buffer_memory_requirements(buf);
            let cached = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT | vk::MemoryPropertyFlags::HOST_CACHED;
            let want = if self.find_mem(req.memory_type_bits, cached).is_some() { cached } else { vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT };
            let _tag = { let loc = std::panic::Location::caller(); umem::memreport::enabled().then(|| umem::memreport::tag_default(umem::memreport::at(loc, "vkback buffer readback"))) };
            let mem = match self.alloc(req, want, true) {
                Ok(m) => m,
                Err(e) => {
                    self.dev.destroy_buffer(buf, None);
                    return Err(e);
                }
            };
            self.dev.bind_buffer_memory(buf, mem, 0).map_err(|e| e.to_string())?;
            let ptr = self.dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| e.to_string())? as *mut u8;
            let addr = self.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buf));
            Ok(Buf { buf, mem, ptr, size, addr })
        }
    }

    /// A mapped buffer in VRAM through the BAR (device local + host visible): GPU reads stay off PCIe.
    #[track_caller]
    pub fn buffer_bar(&self, size: u64, usage: vk::BufferUsageFlags) -> Result<Buf, String> {
        unsafe {
            let usage = usage | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
            let buf = self.dev.create_buffer(&vk::BufferCreateInfo::default().size(size.max(4)).usage(usage), None).map_err(|e| e.to_string())?;
            let req = self.dev.get_buffer_memory_requirements(buf);
            let _tag = { let loc = std::panic::Location::caller(); umem::memreport::enabled().then(|| umem::memreport::tag_default(umem::memreport::at(loc, "vkback buffer bar"))) };
            let mem = self.alloc(req, vk::MemoryPropertyFlags::DEVICE_LOCAL | vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT, true)?;
            self.dev.bind_buffer_memory(buf, mem, 0).map_err(|e| e.to_string())?;
            let ptr = self.dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| e.to_string())? as *mut u8;
            let addr = self.dev.get_buffer_device_address(&vk::BufferDeviceAddressInfo::default().buffer(buf));
            Ok(Buf { buf, mem, ptr, size, addr })
        }
    }

    pub fn free_buf(&self, b: Buf) {
        unsafe {
            self.dev.destroy_buffer(b.buf, None);
            self.dev.free_memory(b.mem, None);
        }
    }

    /// Records with `f`, submits and waits.
    pub fn one_shot(&self, f: impl FnOnce(vk::CommandBuffer)) -> Result<(), String> {
        unsafe {
            let cb = self
                .dev
                .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1))
                .map_err(|e| e.to_string())?[0];
            self.dev.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).map_err(|e| e.to_string())?;
            f(cb);
            self.dev.end_command_buffer(cb).map_err(|e| e.to_string())?;
            let cbs = [cb];
            self.submit(&cbs, None, vk::Fence::null()).map_err(|e| e.to_string())?;
            let _q = queue_lock();
            self.dev.queue_wait_idle(self.queue).map_err(|e| e.to_string())?;
            self.dev.free_command_buffers(self.pool, &cbs);
        }
        Ok(())
    }
}

impl Dev {
    /// Destroys the samplers of [`layout::sampler`](crate::layout::sampler); nothing may use them any more.
    pub fn destroy_samplers(&self) {
        for (_, s) in umem::lockwait::lock(&self.samplers).unwrap_or_else(|e| e.into_inner()).drain() {
            // SAFETY: made on this device, and the caller's pipelines and descriptors are gone.
            unsafe { self.dev.destroy_sampler(s, None) };
        }
    }

    /// Submits `cbs` to the device queue (`submit_on`).
    pub fn submit(&self, cbs: &[vk::CommandBuffer], signal: Option<(vk::Semaphore, u64)>, fence: vk::Fence) -> ash::prelude::VkResult<()> {
        submit_on(&self.dev, self.queue, self.keep.as_deref(), cbs, signal, fence)
    }
}

/// Every submission to the device queue goes here. With umem owning the device, it waits for the
/// sparse binds queued before it and publishes the timeline value it signals, so umem's unbinds wait for
/// it (`umem::Memory::queue_submit`, the port of vkd3d-proton's sparse flush on the queue timeline,
/// command.c:26335-26385; victory-gpu tiles.rs keeps UpdateTileMappings on the queue for the same reason).
pub fn submit_on(dev: &Device, queue: vk::Queue, mem: Option<&umem::Memory>, cbs: &[vk::CommandBuffer], signal: Option<(vk::Semaphore, u64)>, fence: vk::Fence) -> ash::prelude::VkResult<()> {
    let _q = queue_lock();
    match mem {
        Some(m) => m.queue_submit(queue, cbs, signal, fence),
        None => {
            let (ss, sv) = match signal { Some((s, v)) => (vec![s], vec![v]), None => (vec![], vec![]) };
            let mut tsi = vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&sv);
            unsafe { dev.queue_submit(queue, &[vk::SubmitInfo::default().command_buffers(cbs).signal_semaphores(&ss).push_next(&mut tsi)], fence) }
        }
    }
}

/// The device queue is shared by vkback's renderer, its submission thread and umem's copies
/// (vkback-unix `gpu_run`, title threads): Vulkan wants submissions to one queue serialised.
static QUEUE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held while submitting to (or presenting on, or waiting idle for) the device queue.
pub fn queue_lock() -> std::sync::MutexGuard<'static, ()> {
    umem::lockwait::lock(&QUEUE).unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn mesa(major: u32, minor: u32, patch: u32) -> u32 {
        (major << 22) | (minor << 12) | patch
    }

    #[test]
    fn a_radv_older_than_the_minimum_is_warned_about() {
        let radv = vk::DriverId::MESA_RADV;
        // Below: the release before (and 26.3.1-devel, which reads as 26.3.0), an older one, a development build.
        assert!(old_mesa(radv, mesa(26, 3, 0), "Mesa 26.3.0").is_some());
        assert!(old_mesa(radv, mesa(26, 1, 6), "Mesa 26.1.6").is_some());
        assert!(old_mesa(radv, mesa(25, 99, 99), "Mesa 26.0.0-devel").is_some());
        // At or above it, a later development build, and any other driver.
        assert!(old_mesa(radv, mesa(26, 3, 1), "Mesa 26.3.1").is_none());
        assert!(old_mesa(radv, mesa(26, 99, 99), "Mesa 27.0.0-devel").is_none());
        assert!(old_mesa(radv, mesa(27, 0, 0), "Mesa 27.0.0").is_none());
        assert!(old_mesa(vk::DriverId::AMD_PROPRIETARY, mesa(2, 0, 0), "").is_none());
        let w = old_mesa(radv, mesa(26, 1, 6), "Mesa 26.1.6").unwrap();
        assert!(w.contains("RADV 26.1.6") && w.contains("Mesa 26.3.1"), "{w}");
    }
}
