//! Pipelines made off the submit thread, and the pipeline cache on disk.
//!
//! Mirrors the D3D12 path (`victory-gpu` pipeline/make.rs): a first use queues the pipeline for
//! the workers and waits for it; unlike the D3D12 path's half-second budget, the draw or dispatch
//! waits until it is made (pipewait.rs: no drops). Everything a worker needs is owned
//! by its [`Job`]: SPIR-V, the layout (made on the submit thread, cheap) and the graphics state
//! with its vertex input already worked out.
//!
//! The `VkPipelineCache` is shared by the workers (it is internally synchronised) and saved to
//! `~/.cache/victory/vkback/` (`$XDG_CACHE_HOME` first); the driver checks that saved data
//! belongs to this device and driver and ignores it otherwise.
use ash::vk;
use frame::objects::PipelineInfo;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

/// Refuse an unreadable graphics description before translating or building a layout.
pub(crate) fn build_info(info: Option<&PipelineInfo>) -> Result<&PipelineInfo, &'static str> {
    let info = info.ok_or("pipeline object unknown")?;
    if info.graphics_bad {
        return Err("invalid graphics pipeline state");
    }
    Ok(info)
}

/// The graphics part of a job.
pub struct Gfx {
    pub g: frame::gfx::GraphicsState,
    pub vbinds: Vec<vk::VertexInputBindingDescription>,
    pub vattrs: Vec<vk::VertexInputAttributeDescription>,
}

/// One pipeline to make: `id` (the title's pipeline object) and `n` (which request, so a result
/// for an object that went meanwhile is recognised).
pub struct Job {
    pub id: u64,
    pub n: u64,
    /// Each stage with its SPIR-V and the wave sizes its DXIL asks for (`shader::Waves`, for
    /// [`subgroup_size`]; `None` for the rectangle geometry stage and caches made before them).
    pub stages: Vec<(vk::ShaderStageFlags, Code, Option<crate::shader::Waves>)>,
    pub layout: vk::PipelineLayout,
    pub gfx: Option<Gfx>,
    /// A build ahead (premake.rs): made with no `VkPipelineCache` on the idle queue, and let go
    /// by its worker unless a draw asked for it meanwhile (`Book::finish`).
    pub ahead: Option<Arc<crate::premake::Book>>,
    /// When it was handed to the workers (waitlog.rs).
    pub queued: std::time::Instant,
}

/// Pipelines made whose shaders use fragment shader interlock, and those whose alpha to coverage
/// was turned off because the pixel shader writes the sample mask (`pipestate::spirv_uses`).
pub static INTERLOCK_PIPES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static A2C_OFF_PIPES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Graphics pipelines made with conservative rasterization (since the start).
pub static CONSERVATIVE_PIPES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Dual-source graphics pipelines made (dualsrc.rs), those whose pixel shader's second target was
/// moved to source 1, and those with outputs at Location 2 and up left in place (since the start).
pub static DUAL_SOURCE_PIPES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub type Done = (u64, u64, Result<vk::Pipeline, String>);

/// A stage's SPIR-V: in hand, or a translated shader's that the maker reads on its own thread
/// from the shader database (live: a read of the cache file, 200 KB on average and up to several
/// MB, took ~17 ms on the renderer thread, a cause of the world's frame spikes, greenfield/main-cpu
/// g5; and SPIR-V read ahead for every queued pipeline would sit in memory).
pub enum Code {
    Words(Vec<u32>),
    /// In memory and shared (a rectangle geometry stage, `shader::Mem`).
    Shared(std::sync::Arc<Vec<u32>>),
    /// The translation of console shader (stage, hash): `Tools::code`.
    Db(crate::shader::Tools, String, String),
}

impl Code {
    fn words(&self) -> Result<std::borrow::Cow<'_, [u32]>, String> {
        match self {
            Code::Words(w) => Ok(std::borrow::Cow::Borrowed(w)),
            Code::Shared(w) => Ok(std::borrow::Cow::Borrowed(w)),
            // Whole words with the magic number, or an error (then the row is removed and counted,
            // and the shader translated again at its next need).
            Code::Db(tools, stage, hash) => tools.code(stage, hash).map(std::borrow::Cow::Owned),
        }
    }
}

/// Compute stages made with 64 lanes because their cache had no wave sizes (`Translated::waves`
/// `None`, a cache from before gpu-3), and those made with the size vkd3d-proton would pick.
pub static WAVES_UNKNOWN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static WAVE32_STAGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The device's widest subgroup (`Dev`, as the translator is told: `shader::Host`).
pub static LANES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(64);

/// The required subgroup size of a stage on a device with subgroups of up to `lanes`, 0 lanes = none
/// (`None`). Mesh and task stages keep 64 lanes: RADV compiles mesh shaders as wave64 anyway
/// (vkback-descriptors-and-hangs.md, `api_subgroup_size 64`), and the choice below was only
/// measured for compute. Graphics stages ask for none (as before). With 32 lanes the translator
/// wrote the console's 64-lane programs for 32 (victory-shader `host_max_wave`, shaders-dxil-spirv.md).
fn stage_size(st: vk::ShaderStageFlags, waves: Option<crate::shader::Waves>, lanes: u32) -> Option<u32> {
    // AGENTS.md rule 29: a compute stage runs at the wave size the console ran it ([`console_size`]),
    // never forced against a declaration. The A/B switch VKB_WAVES (64, vkd3d, driver) and its bisect
    // list VKB_WAVES_ONLY were removed in the instance-node merge (2026-11-29, rule 28): their removal
    // condition was met (the prison interior is lit at console sizes with the structure builder on).
    match st {
        vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::TASK_EXT => (lanes >= 64).then_some(64),
        vk::ShaderStageFlags::COMPUTE => match waves {
            Some(w) => {
                let n = console_size(w);
                if n == 32 {
                    WAVE32_STAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Some(n.min(lanes))
            }
            // (counted, reported with the pipeline counts: a cache made before the wave sizes were kept)
            None => {
                WAVES_UNKNOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Some(64.min(lanes))
            }
        },
        _ => None,
    }
}

/// The subgroup size the console ran a compute stage with: what its `[WaveSize]` declares (resolved
/// as vkd3d-proton resolves a declared size; a range it leaves to the driver gets 64), else 64
/// lanes, the console's default for programs without one. No heuristic: dxil-spirv's guess put
/// console 64-lane programs on 32 lanes and the prison interior went black (84ccf3e7, bisect3).
pub fn console_size(w: crate::shader::Waves) -> u32 {
    if w.min == 0 {
        return 64;
    }
    subgroup_size(crate::shader::Waves { heuristic_min: 0, heuristic_max: 0, ..w }, true).unwrap_or(64)
}

/// The subgroup size vkd3d-proton requires for a compute stage on a device with waves of 32 to 64
/// lanes (RDNA), `None` where it requires none and lets the driver choose. Mirrors
/// vkd3d-shader dxil.c:1713-1765 (`promote_wave_size_heuristics`: with no `[WaveSize]`,
/// dxil-spirv's heuristic maximum, else minimum, becomes the preferred size) and state.c:3195-3283
/// (`vkd3d_setup_shader_stage`: only for shaders with subgroup operations or a `[WaveSize]`; the
/// preferred size if the device has it; a range the device exceeds clamped to its top on AMD).
/// Left out: the wave64-only and Intel branches and the app quirks (no such device or app here).
/// Where vkd3d-proton requires nothing, RADV chooses (64 lanes for this title's 64-thread groups,
/// <scratch>/gpu3/sh/stats-w0).
pub fn subgroup_size(w: crate::shader::Waves, subgroups: bool) -> Option<u32> {
    const LANES_MIN: u32 = 32;
    const LANES_MAX: u32 = 64;
    let mut preferred = w.preferred;
    if w.min == 0 {
        if w.heuristic_max != 0 && LANES_MAX > w.heuristic_max && LANES_MIN <= w.heuristic_max {
            preferred = w.heuristic_max;
        } else if w.heuristic_min != 0 && LANES_MAX >= w.heuristic_min && LANES_MIN < w.heuristic_min {
            preferred = w.heuristic_min;
        }
    }
    let max = if w.max == 0 { w.min } else { w.max };
    if !(subgroups || w.min != 0) {
        return None;
    }
    if preferred != 0 && (LANES_MIN..=LANES_MAX).contains(&preferred) {
        Some(preferred)
    } else if max != 0 && max < LANES_MIN {
        None
    } else if w.min != 0 && (w.min > LANES_MIN || max < LANES_MAX) {
        Some(max.min(LANES_MAX))
    } else {
        None
    }
}

/// Makes the pipeline of `job` (any thread).
pub fn make(dev: &ash::Device, cache: vk::PipelineCache, job: &Job) -> Result<vk::Pipeline, String> {
    let t0 = std::time::Instant::now();
    let r = make_with(dev, cache, job, vk::PipelineCreateFlags::empty());
    crate::frec::add(crate::frec::C::PipeN, 1);
    crate::frec::add(crate::frec::C::PipeUs, t0.elapsed().as_micros() as u64);
    r
}

/// [`make`] with extra creation flags for a compute pipeline (the offline cost tool's capture
/// flags, vk-xlcost): the same SPIR-V patches and subgroup sizes as a run.
pub fn make_with(dev: &ash::Device, cache: vk::PipelineCache, job: &Job, extra: vk::PipelineCreateFlags) -> Result<vk::Pipeline, String> {
    make_fed(dev, cache, job, extra, None)
}

/// [`make_with`]; `feedback` takes the driver's creation feedback of a graphics pipeline (tests).
fn make_fed(dev: &ash::Device, cache: vk::PipelineCache, job: &Job, extra: vk::PipelineCreateFlags, feedback: Option<&mut vk::PipelineCreationFeedback>) -> Result<vk::Pipeline, String> {
    unsafe {
        let mut modules = vec![];
        let mut uses = crate::pipestate::SpirvUses::default();
        for (stage, code, _) in &job.stages {
            let code_of = code;
            let mut code = match code.words() {
                Ok(c) => c,
                Err(e) => {
                    for m in modules {
                        dev.destroy_shader_module(m, None);
                    }
                    return Err(e);
                }
            };
            // Globally coherent accesses run in the device scope, as on the console (coherent.rs).
            crate::coherent::device_scope(&mut code);
            // Dual-source blending: SV_Target1 is blend source 1 (dualsrc.rs, vkd3d-proton state.c:3154).
            if *stage == vk::ShaderStageFlags::FRAGMENT && job.gfx.as_ref().is_some_and(|g| crate::dualsrc::is_dual_source(&g.g.blend[0])) {
                let a = crate::dualsrc::apply(&mut code);
                use std::sync::atomic::Ordering::Relaxed;
                DUAL_SOURCE_PIPES[0].fetch_add(1, Relaxed);
                DUAL_SOURCE_PIPES[1].fetch_add(a.moved as u64, Relaxed);
                DUAL_SOURCE_PIPES[2].fetch_add(u64::from(a.higher > 0), Relaxed);
            }
            // VKB_VALDUMP: every intermediate value of one pixel shader (valdump.rs, debug).
            if *stage == vk::ShaderStageFlags::FRAGMENT
                && let Code::Db(_, _, hash) = code_of
            {
                crate::valdump::maybe_patch(&mut code, hash);
            }
            let u = crate::pipestate::spirv_uses(&code);
            uses.interlock |= u.interlock;
            uses.subgroups |= u.subgroups;
            uses.writes_sample_mask |= u.writes_sample_mask && *stage == vk::ShaderStageFlags::FRAGMENT;
            match dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None) {
                Ok(m) => modules.push(m),
                Err(e) => {
                    for m in modules {
                        dev.destroy_shader_module(m, None);
                    }
                    return Err(e.to_string());
                }
            }
        }
        let lanes = LANES.load(std::sync::atomic::Ordering::Relaxed);
        let mut sizes: Vec<vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo> = job.stages.iter().map(|(st, _c, w)| vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default().required_subgroup_size(stage_size(*st, *w, lanes).unwrap_or(0))).collect();
        let mut sci = vec![];
        for (((st, _, _), m), sz) in job.stages.iter().zip(&modules).zip(sizes.iter_mut()) {
            let mut ci = vk::PipelineShaderStageCreateInfo::default().stage(*st).module(*m).name(c"main");
            if sz.required_subgroup_size != 0 {
                ci = ci.push_next(sz);
            }
            sci.push(ci);
        }
        crate::waitlog::to_driver();
        let r = match &job.gfx {
            Some(g) => make_gfx(dev, cache, g, &sci, job.layout, &uses, feedback),
            None => {
                let ci = vk::ComputePipelineCreateInfo::default().flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT | extra).stage(sci[0]).layout(job.layout);
                dev.create_compute_pipelines(cache, &[ci], None).map(|p| p[0]).map_err(|(_, e)| format!("compute pipeline: {e}"))
            }
        };
        for m in modules {
            dev.destroy_shader_module(m, None);
        }
        if uses.interlock && r.is_ok() {
            INTERLOCK_PIPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        r
    }
}

/// Dynamic state of every graphics pipeline, recorded at each draw (`pipestate::ListState::record`).
/// Viewports and scissors with their counts (viewport.rs, command.c:8406). Depth write enable and the
/// stencil write mask are dynamic as in vkd3d-proton (state.c:4764,
/// command.c:8481-8493): the bound DSV's read-only flags turn them off.
pub const DYNAMIC: [vk::DynamicState; 7] = [
    vk::DynamicState::VIEWPORT_WITH_COUNT,
    vk::DynamicState::SCISSOR_WITH_COUNT,
    vk::DynamicState::STENCIL_REFERENCE,
    vk::DynamicState::BLEND_CONSTANTS,
    vk::DynamicState::DEPTH_BOUNDS,
    vk::DynamicState::DEPTH_WRITE_ENABLE,
    vk::DynamicState::STENCIL_WRITE_MASK,
];
/// Dynamic input assembly state of pipelines with a vertex stage (a mesh pipeline must not have it,
/// VUID-VkGraphicsPipelineCreateInfo-pDynamicStates-07065). Primitive restart is dynamic as in
/// vkd3d-proton (state.c:4807, set per draw at command.c:8542): it depends on the topology.
pub const DYNAMIC_INPUT: [vk::DynamicState; 2] = [vk::DynamicState::PRIMITIVE_TOPOLOGY, vk::DynamicState::PRIMITIVE_RESTART_ENABLE];

/// Whether a graphics pipeline with `bindings` vertex buffer bindings has their strides as dynamic
/// state (VK_DYNAMIC_STATE_VERTEX_INPUT_BINDING_STRIDE): one with vertex inputs. The one place that
/// says so, for the pipeline's creation and for the vertex bind cache, which must bind again after
/// a pipeline without it (`pipestate::DynSet::pipeline`).
pub fn strides_dynamic(bindings: usize) -> bool {
    bindings > 0
}

/// VK_EXT_depth_clip_enable is on (umem's device, `Dev::from_umem`): pipelines clamp depth always and
/// clip by DepthClipEnable, as vkd3d-proton (state.c:3772-3782); else depth clamp stands in for "no
/// clip" (state.c:3742), which also leaves depth unclamped where the title clips.
pub static DEPTH_CLIP_EXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The constant depth bias and, where a float format stands in for the depth format's 16 bits
/// (`d16_as_d32`: `fmt::d16_as_d32`), the representation that keeps the console's unit: 2^-16 as 256
/// units of 2^-24 (VK_EXT_depth_bias_control, which `Dev::from_umem` requires then; vkd3d-proton forces
/// the same representation for D16 and D24, `vkd3d_get_depth_bias_representation`).
pub(crate) fn depth_bias(bias: i32, d16_as_d32: bool) -> (f32, Option<vk::DepthBiasRepresentationInfoEXT<'static>>) {
    if d16_as_d32 {
        let info = vk::DepthBiasRepresentationInfoEXT::default()
            .depth_bias_representation(vk::DepthBiasRepresentationEXT::LEAST_REPRESENTABLE_VALUE_FORCE_UNORM)
            .depth_bias_exact(true);
        (bias as f32 * 256.0, Some(info))
    } else {
        (bias as f32, None)
    }
}

/// The rasterizer's depth clamp and, with the extension, its depth clip info for DepthClipEnable `clip`.
pub(crate) fn depth_clip(clip: bool, ext: bool) -> (bool, Option<vk::PipelineRasterizationDepthClipStateCreateInfoEXT<'static>>) {
    if ext {
        (true, Some(vk::PipelineRasterizationDepthClipStateCreateInfoEXT::default().depth_clip_enable(clip)))
    } else {
        (!clip, None)
    }
}

fn make_gfx(dev: &ash::Device, cache: vk::PipelineCache, gx: &Gfx, sci: &[vk::PipelineShaderStageCreateInfo], layout: vk::PipelineLayout, uses: &crate::pipestate::SpirvUses, feedback: Option<&mut vk::PipelineCreationFeedback>) -> Result<vk::Pipeline, String> {
    use crate::fmt;
    let g = &gx.g;
    let vi = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&gx.vbinds).vertex_attribute_descriptions(&gx.vattrs);
    let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    // Counts set per draw (VIEWPORT_WITH_COUNT, viewport.rs), as vkd3d-proton (state.c dynamic viewports).
    let vp = vk::PipelineViewportStateCreateInfo::default();
    // D3D12_COMPARISON_FUNC 1..=8 and D3D12_STENCIL_OP 1..=8 map to Vulkan's 0..=7. Compare 0 is
    // D3D12_COMPARISON_FUNC_NONE (d3d12.h, for a disabled test) and a stencil op of 0 passes while
    // stencil is off; anything else D3D12 does not define: a rule-32 error, passed on as before.
    let cmp = |n: u32| {
        if n > 8 {
            umem::loud::fail("pipeline comparison function outside D3D12's 0..8", || format!("vkback: value {n}"));
        }
        vk::CompareOp::from_raw(n.saturating_sub(1) as i32)
    };
    let sop = |n: u32| {
        if n > 8 || (n == 0 && g.stencil_enable) {
            umem::loud::fail("pipeline stencil op outside D3D12's 1..8", || format!("vkback: value {n}"));
        }
        vk::StencilOp::from_raw(n.saturating_sub(1) as i32)
    };
    if !(2..=3).contains(&g.fill_mode) {
        umem::loud::fail("pipeline fill mode outside D3D12's 2..3 (solid)", || format!("vkback: value {}", g.fill_mode));
    }
    if !(1..=3).contains(&g.cull_mode) {
        umem::loud::fail("pipeline cull mode outside D3D12's 1..3 (none)", || format!("vkback: value {}", g.cull_mode));
    }
    let (clamp, mut clip_info) = depth_clip(g.depth_clip, DEPTH_CLIP_EXT.load(std::sync::atomic::Ordering::Relaxed));
    let (bias, mut bias_info) = depth_bias(g.depth_bias, fmt::d16_as_d32(g.depth_format));
    let rs = vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(clamp)
        .polygon_mode(if g.fill_mode == 2 { vk::PolygonMode::LINE } else { vk::PolygonMode::FILL })
        .cull_mode(match g.cull_mode { 2 => vk::CullModeFlags::FRONT, 3 => vk::CullModeFlags::BACK, _ => vk::CullModeFlags::NONE })
        .front_face(if g.front_ccw { vk::FrontFace::COUNTER_CLOCKWISE } else { vk::FrontFace::CLOCKWISE })
        .depth_bias_enable(g.depth_bias != 0 || g.slope_scaled_bias != 0.0)
        .depth_bias_constant_factor(bias)
        .depth_bias_clamp(g.depth_bias_clamp)
        .depth_bias_slope_factor(g.slope_scaled_bias)
        .line_width(1.0);
    // ConservativeRaster ON: overestimate, no extra size, as vkd3d-proton rs_conservative_info_from_d3d12
    // (state.c:3757-3770). `host_state` has turned it off where the device lacks the extension.
    let mut cons = vk::PipelineRasterizationConservativeStateCreateInfoEXT::default()
        .conservative_rasterization_mode(vk::ConservativeRasterizationModeEXT::OVERESTIMATE)
        .extra_primitive_overestimation_size(0.0);
    let rs = if g.conservative != 0 {
        CONSERVATIVE_PIPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        rs.push_next(&mut cons)
    } else {
        rs
    };
    let rs = match clip_info.as_mut() {
        Some(c) => rs.push_next(c),
        None => rs,
    };
    let rs = match bias_info.as_mut() {
        Some(b) => rs.push_next(b),
        None => rs,
    };
    // Alpha to coverage and the sample mask (victory-gpu pipeline/host.rs passes BlendState.AlphaToCoverageEnable
    // and SampleMask to vkd3d-proton, which sets them at state.c:4600 and 4636). Alpha to coverage goes off when
    // the pixel shader writes the sample mask (vkd3d-proton state.c:5092-5094). One mask word: at most 32 samples.
    let a2c = g.alpha_to_coverage && !uses.writes_sample_mask;
    if g.alpha_to_coverage && uses.writes_sample_mask {
        A2C_OFF_PIPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let mask = [g.sample_mask];
    let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::from_raw(g.samples.max(1))).sample_mask(&mask).alpha_to_coverage_enable(a2c);
    let face = |f: &[u32; 4]| {
        vk::StencilOpState::default().fail_op(sop(f[0])).depth_fail_op(sop(f[1])).pass_op(sop(f[2])).compare_op(cmp(f[3])).compare_mask(u32::from(g.stencil_read_mask)).write_mask(u32::from(g.stencil_write_mask))
    };
    let dfmt = if g.depth_format != 0 {
        fmt::dxgi(g.depth_format, true).map_or_else(
            || {
                umem::loud::fail("pipeline depth format not mapped (made without depth)", || format!("vkback: DXGI format {}", g.depth_format));
                vk::Format::UNDEFINED
            },
            |f| f.0,
        )
    } else {
        vk::Format::UNDEFINED
    };
    // The depth bounds test (victory-gpu c96b4f2b, pipeline/host.rs `graphics_depth_bounds_pipeline`): only with a
    // depth aspect to test, as vkd3d-proton state.c:5585-5590 turns it off for formats without one.
    let depth_bounds = g.depth_bounds && fmt::is_depth(dfmt);
    let ds = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(g.depth_enable)
        .depth_write_enable(g.depth_write_mask != 0)
        .depth_compare_op(cmp(g.depth_func))
        .depth_bounds_test_enable(depth_bounds)
        .stencil_test_enable(g.stencil_enable)
        .front(face(&g.stencil_faces[0]))
        .back(face(&g.stencil_faces[1]));
    let mut cfmt = vec![];
    let mut att = vec![];
    // Dual-source blending writes render target 0 only: vkd3d-proton zeroes the other targets' blend
    // state and keeps only RT 0 active (state.c:5670-5679), so they are not written (dualsrc.rs).
    let dual = crate::dualsrc::is_dual_source(&g.blend[0]);
    for i in 0..g.rt_count as usize {
        let f = fmt::dxgi(g.rt_formats[i], false).map_or_else(
            || {
                if g.rt_formats[i] != 0 {
                    umem::loud::fail("pipeline render target format not mapped (target not written)", || format!("vkback: target {i} DXGI format {}", g.rt_formats[i]));
                }
                vk::Format::UNDEFINED
            },
            |f| f.0,
        );
        cfmt.push(f);
        if dual && i > 0 {
            att.push(vk::PipelineColorBlendAttachmentState::default());
            continue;
        }
        let b = if g.independent_blend { &g.blend[i] } else { &g.blend[0] };
        let mut a = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::from_raw(u32::from(b.write_mask)));
        if b.blend_enable {
            a = a
                .blend_enable(true)
                .src_color_blend_factor(fmt::blend_factor(b.src))
                .dst_color_blend_factor(fmt::blend_factor(b.dst))
                .color_blend_op(fmt::blend_op(b.op))
                .src_alpha_blend_factor(fmt::blend_factor(b.src_alpha))
                .dst_alpha_blend_factor(fmt::blend_factor(b.dst_alpha))
                .alpha_blend_op(fmt::blend_op(b.op_alpha));
        }
        att.push(a);
    }
    let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&att);
    let is_mesh = sci.iter().any(|x| x.stage == vk::ShaderStageFlags::MESH_EXT);
    let mut dyn_states = DYNAMIC.to_vec();
    if !is_mesh {
        dyn_states.extend(DYNAMIC_INPUT);
    }
    if strides_dynamic(gx.vbinds.len()) {
        dyn_states.push(vk::DynamicState::VERTEX_INPUT_BINDING_STRIDE);
    }
    let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
    let mut ri = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&cfmt).depth_attachment_format(if fmt::is_depth(dfmt) { dfmt } else { vk::Format::UNDEFINED }).stencil_attachment_format(if fmt::has_stencil(dfmt) { dfmt } else { vk::Format::UNDEFINED });
    let mut ci = vk::GraphicsPipelineCreateInfo::default().flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT).stages(sci);
    if !is_mesh {
        ci = ci.vertex_input_state(&vi).input_assembly_state(&ia);
    }
    let ci = ci.viewport_state(&vp).rasterization_state(&rs).multisample_state(&ms).depth_stencil_state(&ds).color_blend_state(&cb).dynamic_state(&dy).layout(layout).push_next(&mut ri);
    let mut fed;
    let ci = match feedback {
        Some(f) => {
            fed = vk::PipelineCreationFeedbackCreateInfo::default().pipeline_creation_feedback(f);
            ci.push_next(&mut fed)
        }
        None => ci,
    };
    unsafe { dev.create_graphics_pipelines(cache, &[ci], None) }.map(|p| p[0]).map_err(|(_, e)| format!("graphics pipeline: {e}"))
}

/// The workers: jobs in, results out (with a condition variable for whoever waits).
pub struct Workers {
    queue: Arc<(Mutex<Queues>, Condvar)>,
    pub done: Arc<(Mutex<Vec<Done>>, Condvar)>,
    /// Threads made (`all`): the most that may work at once.
    pub all: usize,
}

/// Pipeline workers during play (3): few, beside the title's own
/// threads. While the renderer waits for pipelines (a draw's wait, the compile hold) or the store's
/// warm-up is starting recorded pipelines, every worker works ([`busy_threads`]: all cores but
/// two), as the user asked (2026-11-27: the precompile used 3 of 16 cores while the game waited).
pub fn play_threads() -> usize {
    3
}

/// Workers while loading or waiting for pipelines: all cores but two (at least the play count).
pub fn busy_threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    cores.saturating_sub(2).max(play_threads())
}

/// Jobs not taken yet: those a draw waits for go first, the warm-up's after them, builds ahead
/// last (a draw that wants a pipeline still queued for the warm-up or ahead moves it forward,
/// `promote`).
#[derive(Default)]
struct Queues {
    urgent: std::collections::VecDeque<Job>,
    warm: std::collections::VecDeque<Job>,
    idle: std::collections::VecDeque<Job>,
    closed: bool,
    /// Workers with an index below this take jobs; the others wait ([`Workers::set_active`]).
    active: usize,
}

impl Queues {
    /// The next job for worker `i`, if it is active: urgent, then warm-up, then ahead.
    fn next(&mut self, i: usize) -> Option<Job> {
        if i >= self.active {
            return None;
        }
        self.urgent.pop_front().or_else(|| self.warm.pop_front()).or_else(|| self.idle.pop_front())
    }

    fn is_empty(&self) -> bool {
        self.urgent.is_empty() && self.warm.is_empty() && self.idle.is_empty()
    }

    /// `id` waited for: from the warm-up's or the idle queue to the end of the urgent one.
    fn promote(&mut self, id: u64) {
        for q in [&mut self.warm, &mut self.idle] {
            if let Some(at) = q.iter().position(|j| j.id == id) {
                let job = q.remove(at).unwrap();
                self.urgent.push_back(job);
                return;
            }
        }
    }
}

impl Workers {
    /// `all` threads, `active` of them taking jobs at first.
    pub fn new(dev: &ash::Device, cache: vk::PipelineCache, all: usize, active: usize) -> Workers {
        let all = all.max(1);
        let queue: Arc<(Mutex<Queues>, Condvar)> = Arc::new((Mutex::new(Queues { active: active.clamp(1, all), ..Default::default() }), Condvar::new()));
        let done: Arc<(Mutex<Vec<Done>>, Condvar)> = Arc::default();
        for i in 0..all {
            let (dev, queue, done) = (dev.clone(), queue.clone(), done.clone());
            let _ = std::thread::Builder::new().name(format!("vkback-pipe{i}")).spawn(move || {
                loop {
                    let job = {
                        let mut q = umem::lockwait::lock(&queue.0).unwrap_or_else(|e| e.into_inner());
                        loop {
                            if q.closed && q.is_empty() {
                                return;
                            }
                            if let Some(j) = q.next(i) {
                                break j;
                            }
                            q = queue.1.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    // A build ahead goes into the driver's caches only, never our growing file.
                    let with = if job.ahead.is_some() { vk::PipelineCache::null() } else { cache };
                    let made = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&dev, with, &job))).unwrap_or_else(|_| Err("pipeline make panicked".into()));
                    // (A draw may wait for a build ahead that has begun: its making is kept too.)
                    let r = if crate::shaderstore::is_warm_id(job.id) { made() } else { crate::waitlog::making(job.id, job.queued, job.ahead.is_some(), made) };
                    let push = |d: Done| {
                        umem::lockwait::lock(&done.0).unwrap_or_else(|e| e.into_inner()).push(d);
                        done.1.notify_all();
                    };
                    match &job.ahead {
                        Some(book) => book.finish(job.id, job.n, r, |p| unsafe { dev.destroy_pipeline(p, None) }, push),
                        None => push((job.id, job.n, r)),
                    }
                }
            });
        }
        Workers { queue, done, all }
    }

    /// How many workers take jobs from now on (1..=all); the others finish their job and wait.
    pub fn set_active(&self, n: usize) {
        let mut q = umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner());
        let n = n.clamp(1, self.all);
        if q.active != n {
            q.active = n;
            drop(q);
            self.queue.1.notify_all();
        }
    }

    /// Jobs not taken by a worker yet (urgent, warm-up).
    pub fn queued(&self) -> (usize, usize) {
        let q = umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner());
        (q.urgent.len(), q.warm.len())
    }

    /// Queues `job`: first in line when a draw waits for it (`urgent`), else behind those.
    #[allow(clippy::result_large_err)] // Err hands the refused job back to the caller, unboxed
    pub fn send(&self, job: Job, urgent: bool) -> Result<(), Job> {
        let mut q = umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return Err(job);
        }
        if urgent { q.urgent.push_back(job) } else { q.warm.push_back(job) }
        drop(q);
        // All: a waiting worker above the active count would take the wake-up and wait again.
        self.queue.1.notify_all();
        Ok(())
    }

    /// Queues a build ahead (premake.rs) behind every other job.
    #[allow(clippy::result_large_err)] // as `send`
    pub fn send_idle(&self, job: Job) -> Result<(), Job> {
        let mut q = umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return Err(job);
        }
        q.idle.push_back(job);
        drop(q);
        self.queue.1.notify_all();
        Ok(())
    }

    /// A draw waits for pipeline `id`: if the warm-up or a build ahead queued it and no worker
    /// took it yet, it goes first.
    pub fn promote(&self, id: u64) {
        umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner()).promote(id);
    }

    /// Takes the finished results; waits up to `timeout` for one if there is none.
    pub fn take(&self, timeout: std::time::Duration) -> Vec<Done> {
        let (lock, cv) = &*self.done;
        let mut v = umem::lockwait::lock(lock).unwrap_or_else(|e| e.into_inner());
        if v.is_empty() && !timeout.is_zero() {
            v = cv.wait_timeout(v, timeout).unwrap_or_else(|e| e.into_inner()).0;
        }
        std::mem::take(&mut *v)
    }

    /// No more jobs: the workers end when the queue is empty.
    pub fn close(&self) {
        umem::lockwait::lock(&self.queue.0).unwrap_or_else(|e| e.into_inner()).closed = true;
        self.queue.1.notify_all();
    }
}

/// The driver and device a pipeline built ahead was built for (premake.rs built mark): vendor,
/// device and the driver's pipeline cache UUID, which changes with its compiler.
pub fn driver_id(props: &vk::PhysicalDeviceProperties) -> String {
    let uuid: String = props.pipeline_cache_uuid.iter().map(|b| format!("{b:02x}")).collect();
    format!("{:04x}-{:04x}-{uuid}", props.vendor_id, props.device_id)
}

/// Where the pipeline cache of this device is kept.
pub fn cache_path(props: &vk::PhysicalDeviceProperties) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("victory").join("vkback").join(format!("pipelines-{}.bin", driver_id(props))))
}

/// Removes the temporary files `save_cache` left when its process was killed mid-save
/// (`<cache>.tmp<pid>` whose pid is not running any more).
fn remove_stale_temps(path: &std::path::Path) {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem().and_then(|s| s.to_str())) else { return };
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let prefix = format!("{stem}.tmp");
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.strip_prefix(&prefix)).and_then(|p| p.parse::<u32>().ok()) else { continue };
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Above this the saved cache is not loaded: a healthy cache of this title is ~100-300 MB. On 2026-11-27 the shared
/// cache had grown to 2.46 GB (saves keep every loaded entry, and RGP runs added RADV's IR text to the entries), and
/// every boot read all of it (docs/learnings/running-the-game.md, "RenderDoc live capture"). One translator version's
/// pipelines are about 250-400 MB on the reference card, and the file keeps every version's entries until it is
/// refused once and rewritten, so 1 GiB holds two to three versions; above the limit every pipeline is made again.
pub const MAX_CACHE_BYTES: u64 = 1 << 30;

/// Why the shared pipeline cache must be neither loaded nor saved in this process, if it must not:
/// `mesa_vk_trace` is MESA_VK_TRACE (any value: RADV keeps shader IR in its pipelines for RGP, and saving would put
/// that into the shared file), `renderdoc` is ENABLE_VULKAN_RENDERDOC_CAPTURE (RenderDoc keeps a copy of
/// vkCreatePipelineCache's initial data for the whole run). Both are external switches, read here only.
pub fn cache_skip_reason(mesa_vk_trace: Option<&str>, renderdoc: Option<&str>) -> Option<&'static str> {
    if mesa_vk_trace.is_some() {
        return Some("MESA_VK_TRACE is set (RADV keeps shader IR for RGP)");
    }
    if renderdoc.is_some_and(|v| !v.is_empty() && v != "0") {
        return Some("ENABLE_VULKAN_RENDERDOC_CAPTURE is on (RenderDoc keeps a copy of the initial data)");
    }
    None
}

/// What `load_cache` did with the saved data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheLoad {
    /// No path, or no file.
    Empty,
    Loaded(u64),
    /// Above `MAX_CACHE_BYTES`: not read, an empty cache instead.
    TooBig(u64),
    /// `cache_skip_reason` said so: not read, an empty cache instead.
    Skipped(&'static str),
}

/// A pipeline cache, with the saved data if there is any (the driver ignores data that is not its), unless
/// `skip` or the size limit says no.
pub fn load_cache(dev: &ash::Device, path: Option<&PathBuf>, skip: Option<&'static str>) -> (vk::PipelineCache, CacheLoad) {
    let mut how = CacheLoad::Empty;
    let mut data = Vec::new();
    if let Some(r) = skip {
        how = CacheLoad::Skipped(r);
    } else if let Some(p) = path {
        remove_stale_temps(p);
        match std::fs::metadata(p).map(|m| m.len()) {
            Ok(n) if n > MAX_CACHE_BYTES => how = CacheLoad::TooBig(n),
            Ok(_) => {
                if let Ok(d) = std::fs::read(p) {
                    how = CacheLoad::Loaded(d.len() as u64);
                    data = d;
                }
            }
            Err(_) => {}
        }
    }
    let ci = vk::PipelineCacheCreateInfo::default().initial_data(&data);
    let cache = unsafe { dev.create_pipeline_cache(&ci, None) }
        .or_else(|_| unsafe { dev.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None) })
        .unwrap_or(vk::PipelineCache::null());
    (cache, how)
}

/// Writes the cache's data to `path` (through a temporary file, so a run stopped meanwhile leaves
/// the old file). Returns the bytes written. The data is everything the cache holds, which includes every entry
/// `load_cache` read: the file only ever grows (entries of pipelines no run makes any more stay). `why` is for
/// the log (waitlog.rs): the driver keeps every other use of `cache` waiting during the copy.
pub fn save_cache(dev: &ash::Device, cache: vk::PipelineCache, path: &PathBuf, why: &str) -> Result<usize, String> {
    if cache == vk::PipelineCache::null() {
        return Ok(0);
    }
    let copy = || unsafe { dev.get_pipeline_cache_data(cache) }.map_err(|e| e.to_string());
    let write = |data: &[u8]| {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = path.with_extension(format!("tmp{}", std::process::id()));
        std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    };
    crate::waitlog::save(why, || crate::lat::thread_usage().1[3], copy, write)
}

#[cfg(test)]
mod tests {
    /// A vertex shader that writes position 0 (spirv-as; SPIR-V 1.6).
    const VS: [u32; 55] = [
        0x07230203, 0x00010600, 0x00070000, 0x0000000a, 0x00000000, 0x00020011, 0x00000001, 0x0003000e,
        0x00000000, 0x00000001, 0x0006000f, 0x00000000, 0x00000001, 0x6e69616d, 0x00000000, 0x00000002,
        0x00040047, 0x00000002, 0x0000000b, 0x00000000, 0x00020013, 0x00000003, 0x00030021, 0x00000004,
        0x00000003, 0x00030016, 0x00000005, 0x00000020, 0x00040017, 0x00000006, 0x00000005, 0x00000004,
        0x00040020, 0x00000007, 0x00000003, 0x00000006, 0x0004003b, 0x00000007, 0x00000002, 0x00000003,
        0x0003002e, 0x00000006, 0x00000008, 0x00050036, 0x00000003, 0x00000001, 0x00000000, 0x00000004,
        0x000200f8, 0x00000009, 0x0003003e, 0x00000002, 0x00000008, 0x000100fd, 0x00010038,
    ];

    /// The fact `premake::mark_key` rests on: RADV's cache entry for a graphics pipeline does not
    /// depend on the depth bias numbers, nor on whether bias is on. Made in order through the
    /// renderer's own `make_gfx` with an empty pipeline cache; the driver's creation feedback says
    /// whether the cache had it. Run again after every Mesa update:
    /// `MESA_SHADER_CACHE_DISABLE=true cargo test -p vkback --locked --lib radv_does_not_hash_depth_bias -- --ignored --nocapture`
    #[test]
    #[ignore = "GPU"]
    fn radv_does_not_hash_depth_bias() {
        use ash::vk;
        use std::sync::atomic::Ordering::Relaxed;
        let off = std::env::var("MESA_SHADER_CACHE_DISABLE").unwrap_or_default();
        assert!(off == "true" || off == "1", "run with MESA_SHADER_CACHE_DISABLE=true");
        let mem = std::sync::Arc::new(umem::Memory::new(umem::Config { chunk_size: 16 << 20, ..Default::default() }).expect("umem"));
        let d = crate::dev::Dev::from_umem(mem).expect("device");
        assert!(crate::dev::is_radv(&d.instance, d.phys), "a fact about RADV");
        let layout = unsafe { d.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default(), None) }.unwrap();
        let cache = unsafe { d.dev.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None) }.unwrap();
        let mut base = frame::gfx::GraphicsState::parse(&[0u8; 328 + 4 + 44 + 52 + 4 + 56]).unwrap();
        // Solid, back faces culled, depth test and write (less), D32_FLOAT_S8X24, one sample.
        (base.fill_mode, base.cull_mode, base.depth_clip) = (3, 3, true);
        (base.depth_enable, base.depth_write_mask, base.depth_func) = (true, 1, 2);
        (base.depth_format, base.samples, base.sample_mask, base.topology) = (20, 1, u32::MAX, 3);
        let stand_in = crate::fmt::D16S8_AS_D32.load(Relaxed);
        let hit = |name: &str, bias: i32, clamp: f32, slope: f32, cull: u32, depth_format: u32| {
            let mut g = base.clone();
            (g.depth_bias, g.depth_bias_clamp, g.slope_scaled_bias, g.cull_mode, g.depth_format) = (bias, clamp, slope, cull, depth_format);
            // The 16-bit formats take the bias representation path (`depth_bias`) with the stand-in on.
            crate::fmt::D16S8_AS_D32.store(stand_in || depth_format == 118, Relaxed);
            let gfx = super::Gfx { g, vbinds: vec![], vattrs: vec![] };
            let job = super::Job { id: 1, n: 1, stages: vec![(vk::ShaderStageFlags::VERTEX, super::Code::Words(VS.to_vec()), None)], layout, gfx: Some(gfx), ahead: None, queued: std::time::Instant::now() };
            let mut fed = vk::PipelineCreationFeedback::default();
            let p = super::make_fed(&d.dev, cache, &job, vk::PipelineCreateFlags::empty(), Some(&mut fed)).expect(name);
            unsafe { d.dev.destroy_pipeline(p, None) };
            assert!(fed.flags.contains(vk::PipelineCreationFeedbackFlags::VALID), "{name}: no feedback");
            let hit = fed.flags.contains(vk::PipelineCreationFeedbackFlags::APPLICATION_PIPELINE_CACHE_HIT);
            println!("{name}: bias ({bias}, {clamp}, {slope}) cull {cull} depth format {depth_format}: {} ({} us)", if hit { "hit" } else { "miss" }, fed.duration / 1000);
            hit
        };
        let got = [
            hit("P0", 0, 0.0, 0.0, 3, 20),
            hit("P1", 0, 0.0015, 1.132_812_5, 3, 20),
            hit("P2", 0, 0.00225, 2.084_375, 3, 20),
            hit("P3", 1, 0.0, 1.0, 3, 20),
            hit("P4", 1, 0.0, 1.0, 3, 118),
            hit("P5", 0, 0.0, 0.0, 2, 20),
        ];
        crate::fmt::D16S8_AS_D32.store(stand_in, Relaxed);
        unsafe {
            d.dev.destroy_pipeline_cache(cache, None);
            d.dev.destroy_pipeline_layout(layout, None);
        }
        assert_eq!(got, [false, true, true, true, true, false], "P0..P5 hit");
    }

    /// Draws first, the warm-up next, builds ahead last; a waited-for build ahead jumps the line;
    /// inactive workers take nothing.
    #[test]
    fn builds_ahead_go_last_unless_a_draw_waits() {
        let job = |id| super::Job { id, n: id, stages: vec![], layout: ash::vk::PipelineLayout::null(), gfx: None, ahead: None, queued: std::time::Instant::now() };
        let mut q = super::Queues { active: 1, ..Default::default() };
        q.idle.push_back(job(1));
        q.idle.push_back(job(2));
        q.warm.push_back(job(3));
        q.urgent.push_back(job(4));
        assert!(q.next(1).is_none(), "worker 1 is not active");
        q.promote(2);
        let order: Vec<u64> = std::iter::from_fn(|| q.next(0)).map(|j| j.id).collect();
        assert_eq!(order, [4, 2, 3, 1]);
        assert!(q.is_empty());
    }

    #[test]
    fn the_cache_lives_under_victory_vkback_and_names_the_device() {
        let mut p = ash::vk::PhysicalDeviceProperties { vendor_id: 0x1002, device_id: 0x7550, ..Default::default() };
        p.pipeline_cache_uuid[0] = 0xab;
        let path = super::cache_path(&p).unwrap();
        let s = path.to_string_lossy();
        assert!(s.contains("victory/vkback/pipelines-1002-7550-ab00"), "{s}");
    }

    #[test]
    fn unreadable_graphics_state_cannot_enter_pipeline_building() {
        use super::{PipelineInfo, build_info};

        let mut info = PipelineInfo { shaders: vec![], graphics: None, graphics_bad: true };
        assert_eq!(build_info(Some(&info)).unwrap_err(), "invalid graphics pipeline state");
        info.graphics_bad = false;
        assert!(build_info(Some(&info)).is_ok(), "pipelines without a graphics blob still work");
    }

    #[test]
    fn capture_tools_turn_the_shared_cache_off() {
        use super::cache_skip_reason as r;
        assert_eq!(r(None, None), None);
        assert_eq!(r(None, Some("0")), None);
        assert_eq!(r(None, Some("")), None);
        assert!(r(Some("rgp"), None).is_some());
        assert!(r(Some(""), None).is_some());
        assert!(r(None, Some("1")).is_some());
    }
}

#[cfg(test)]
mod depth_clip_tests {
    use super::{depth_bias, depth_clip};

    #[test]
    fn a_float_stand_in_for_16_bit_depth_keeps_the_bias_unit() {
        let (bias, info) = depth_bias(-3, false);
        assert!(bias == -3.0 && info.is_none());
        let (bias, info) = depth_bias(-3, true);
        let info = info.unwrap();
        assert_eq!(bias, -768.0);
        assert_eq!(info.depth_bias_representation, ash::vk::DepthBiasRepresentationEXT::LEAST_REPRESENTABLE_VALUE_FORCE_UNORM);
        assert_eq!(info.depth_bias_exact, ash::vk::TRUE);
    }

    #[test]
    fn with_the_extension_depth_is_clamped_and_clipped_by_the_title() {
        let (clamp, info) = depth_clip(false, true);
        assert!(clamp);
        assert_eq!(info.unwrap().depth_clip_enable, ash::vk::FALSE);
        let (clamp, info) = depth_clip(true, true);
        assert!(clamp && info.unwrap().depth_clip_enable == ash::vk::TRUE);
        // Without it: clamp stands in for "no clip" (state.c:3742).
        assert!(depth_clip(false, false).0);
        assert!(depth_clip(true, false).1.is_none());
    }
}

#[cfg(test)]
mod wave_tests {
    use super::{console_size, stage_size, subgroup_size};
    use crate::shader::Waves;
    use ash::vk::ShaderStageFlags as S;

    /// A device of 32 lanes is asked for no more.
    #[test]
    fn no_more_lanes_than_the_device_has() {
        let (none, w32) = (w([0, 0, 0], [0, 0]), w([32, 0, 0], [0, 0]));
        for (lanes, mesh, console64) in [(64, Some(64), Some(64)), (32, None, Some(32))] {
            assert_eq!(stage_size(S::MESH_EXT, None, lanes), mesh);
            assert_eq!(stage_size(S::TASK_EXT, Some(none), lanes), mesh);
            assert_eq!(stage_size(S::COMPUTE, Some(none), lanes), console64);
            assert_eq!(stage_size(S::COMPUTE, None, lanes), console64);
            assert_eq!(stage_size(S::COMPUTE, Some(w32), lanes), Some(32));
            assert_eq!(stage_size(S::FRAGMENT, Some(w32), lanes), None);
        }
    }

    fn w(wave: [u32; 3], hwave: [u32; 2]) -> Waves {
        Waves { min: wave[0], max: wave[1], preferred: wave[2], heuristic_min: hwave[0], heuristic_max: hwave[1] }
    }

    /// The numbers dxil-probe reports for the costliest dispatches of the settled cell
    /// (<scratch>/gpu3/sh, gpu-3 2026-11-27).
    #[test]
    fn picks_as_vkd3d_proton() {
        // 2dc364df (8x4 group, ballots): dxil-spirv suggests at most 32
        assert_eq!(subgroup_size(w([0, 0, 0], [0, 32]), true), Some(32));
        // ... but only shaders with subgroup operations get a size (state.c:3195)
        assert_eq!(subgroup_size(w([0, 0, 0], [0, 32]), false), None);
        // f22a76fc / df11dcd0: [WaveSize(32)] from victory-shader
        assert_eq!(subgroup_size(w([32, 0, 0], [0, 0]), true), Some(32));
        assert_eq!(subgroup_size(w([32, 0, 0], [0, 0]), false), Some(32));
        // 4a05640e (64 threads, ballots) and 4115dd63 (none): the driver's choice
        assert_eq!(subgroup_size(w([0, 0, 0], [0, 0]), true), None);
        assert_eq!(subgroup_size(w([0, 0, 0], [0, 0]), false), None);
        // SM 6.8 ranges: the preferred size, else the device's top within the range
        assert_eq!(subgroup_size(w([32, 64, 64], [0, 0]), true), Some(64));
        assert_eq!(subgroup_size(w([64, 128, 0], [0, 0]), true), Some(64));
        assert_eq!(subgroup_size(w([32, 64, 0], [0, 0]), true), None);
        // a [WaveSize] is not overridden by the heuristic
        assert_eq!(subgroup_size(w([64, 0, 0], [0, 32]), true), Some(64));
    }

    #[test]
    fn console_size_takes_the_declared_size_else_64() {
        // [WaveSize(32)]: 32, with or without a heuristic
        assert_eq!(console_size(w([32, 0, 0], [0, 0])), 32);
        assert_eq!(console_size(w([32, 0, 0], [0, 32])), 32);
        // no [WaveSize]: 64 even where dxil-spirv's heuristic says 32 (the prison case)
        assert_eq!(console_size(w([0, 0, 0], [0, 32])), 64);
        assert_eq!(console_size(w([0, 0, 0], [0, 0])), 64);
        // ranges: as vkd3d resolves them, 64 where it leaves the choice to the driver
        assert_eq!(console_size(w([32, 64, 64], [0, 0])), 64);
        assert_eq!(console_size(w([32, 64, 0], [0, 0])), 64);
    }

    #[test]
    fn probe_line_gives_the_wave_sizes() {
        let line = r#"{"status":"ok","wg":[8,4,1],"wave":[32,0,0],"hwave":[0,32],"warn":"","res":{}}"#;
        assert_eq!(Waves::from_probe(line), Some(w([32, 0, 0], [0, 32])));
        assert_eq!(Waves::from_probe(r#"{"status":"fail"}"#), None);
    }
}
