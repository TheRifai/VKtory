//! The pipeline layout every translated shader is made with: set 0 = the resource descriptor
//! buffer (two mutable bindings, `desc_counts`), set 1 = 2,048 samplers, set 2 = the pipeline's own
//! static samplers (as many embedded immutable samplers as its shaders declare, `with_samplers`),
//! 256 bytes of push constants, all stages. The renderer (`VulkanBackend::with_dev`,
//! `pipeline_layout`) and the offline cost tool (`vk-xlcost`) both make it here, so the tool
//! compiles a shader exactly as a run does (RADV folds the static samplers into the code).
use crate::dev::Dev;
use crate::shader::SamplerDesc;
use crate::viewdesc;
use ash::vk;

pub struct Layout {
    pub sets: [vk::DescriptorSetLayout; 2],
    pub pipe: vk::PipelineLayout,
}

pub(crate) const RESOURCE_SET: u32 = 0;
pub(crate) const IMAGE_BINDING: u32 = 0;
pub(crate) const BUFFER_BINDING: u32 = 1;

/// Slots per resource-descriptor binding (set 0, bindings 0-1) for `heap_slots`: the layout, the
/// null fill and the slot-range check (desccheck.rs) all read it.
///
/// Set 0 is two `VK_DESCRIPTOR_TYPE_MUTABLE_EXT` bindings (one array per descriptor family; the
/// title's heap is plain memory with one descriptor per slot, and the probe `vk-mutprobe` showed
/// RADV holds one descriptor per mutable slot and faults on a descriptor read through the other
/// family's op - so the families get separate arrays, as vkd3d-proton's
/// `VKD3D_BINDLESS_MUTABLE_TYPE_SPLIT_RAW_TYPED` does, `libs/vkd3d/state.c` ~8174-8203):
///
/// - binding 0, the image family (`SAMPLED_IMAGE`, `STORAGE_IMAGE`), addressed by the title's slot
///   (`0..heap_slots`);
/// - binding 1, the buffer family (`UNIFORM_TEXEL_BUFFER`, `STORAGE_TEXEL_BUFFER`,
///   `STORAGE_BUFFER`, `UNIFORM_BUFFER`), the title's slot plus the raw twins at
///   `index + RAW_TWIN` (the raw form of the same view, and heap-picked constant buffers).
///
/// Each family keeps one slot more, `heap_slots`, as a null-filled reserve past the title's views
/// ([`is_reserve`]; desccheck.rs refuses a write there): translated shaders clamp every view index to
/// it (victory-shader `set_vkback_host`, `VKBACK_HEAP_SLOTS`), a raw twin index to the buffer family's
/// last slot, `heap_slots + RAW_TWIN`. Past the buffer family's reserve, vkback's own slots follow,
/// which shaders address bounded (not clamped): the count of view indices that reached the reserve
/// ([`view_past_slot`]), then the views over title memory ([`flat_base`], flatviews.rs). A slot census on the house scene
/// (a contributor-side diagnostic of PR #34, not in the tree) reached the last slot of every
/// binding, so the arrays are sized to exactly those ranges. The per-stage total is
/// `(heap_slots + 1) + (heap_slots + 1 + RAW_TWIN) + 2048 + 9` = 4,589,579 against the device's
/// `maxPerStageResources` 8,388,606 (the seven typed arrays were 12,910,598, 54 % over:
/// `VkGraphicsPipelineCreateInfo-layout-01688`, `VkComputePipelineCreateInfo-layout-01687`,
/// `VkRayTracingPipelineCreateInfoKHR-layout-03428`).
pub fn desc_counts(heap_slots: u32) -> [u32; 2] {
    let typed = heap_slots + 1; // `heap_slots < RAW_TWIN` (`make`): the reserve slot fits below the twins
    [typed, typed + crate::RAW_TWIN]
}

/// Checks that set 0's two mutable bindings fit the layout as `desc_off` addresses them
/// (`boff[b] + slot * dsz[b]`, `descjob.rs`, `VulkanBackend::desc_off`): each binding's `count * dsz`
/// bytes fit before the next binding (or the layout's end) without overlap, and the room a binding
/// has leaves no space for a larger per-slot stride. Alignment padding between bindings or at the
/// end is allowed (the spec lets `vkGetDescriptorSetLayoutSizeEXT` be larger than the sum of the
/// descriptors) and the bindings may be in either order. A stride larger than `dsz` shows as at
/// least `count` bytes of slack; slack under `max(count, 256)` is taken as padding, so on a binding
/// of fewer than 256 slots (tools with a small heap) a slightly larger stride goes unseen.
pub fn check_strides(counts: [u32; 2], boff: &[u64], size0: u64, dsz: [u64; 2]) -> Result<(), String> {
    if boff.len() < 2 || counts[0] == 0 || counts[1] == 0 || dsz[0] == 0 || dsz[1] == 0 {
        return Err(format!("invalid set-0 layout geometry: counts {counts:?}, boff {boff:?}, size0 {size0:#x}, dsz {dsz:?}"));
    }
    for b in 0..2 {
        let o = 1 - b;
        let count = u64::from(counts[b]);
        // The binding's room ends at the other binding's start when that comes after it, else at the layout's end.
        let end = if boff[o] > boff[b] { boff[o] } else { size0 };
        let need = count * dsz[b];
        let room = end.checked_sub(boff[b]).ok_or_else(|| format!("binding {b} offset {:#x} past the layout's end {size0:#x}", boff[b]))?;
        if room < need {
            return Err(format!("mutable descriptor binding {b}: {count} slots of {} bytes need {need:#x}, room {room:#x} (boff {boff:?}, size0 {size0:#x})", dsz[b]));
        }
        if room - need >= count.max(256) {
            return Err(format!(
                "mutable descriptor binding {b} stride larger than dsz[{b}] {}: room {room:#x} across {count} slots (slack {:#x})",
                dsz[b],
                room - need
            ));
        }
    }
    Ok(())
}

/// The heap's view slots: the title's 1,245,184 (both console versions). The run and the tools (vk-xlcost,
/// vk-mutprobe) all take it from here. Translated shaders clamp view indices to slot `HEAP_SLOTS`: it
/// is the translator's `VKBACK_HEAP_SLOTS` (checked equal by `reserve_and_host_slots_lie_where_the_translator_clamps`;
/// vkback builds without the translator, as `RAW_TWIN` does).
pub const HEAP_SLOTS: u32 = 1_245_184;
const _: () = assert!(
    HEAP_SLOTS > 0 && flat_base(HEAP_SLOTS) + crate::flatviews::SLOTS <= crate::RAW_TWIN,
    "the family slots, their reserve slots and vkback's own slots past them must stay below the raw twins"
);

/// The buffer family's slot of the count of view indices that reached the reserve slot, counted from
/// the reserve (victory-shader `VIEW_PAST`, checked equal with `HEAP_SLOTS`; pastcount.rs reports it).
const VIEW_PAST: u32 = 1;
pub const fn view_past_slot(heap_slots: u32) -> u32 {
    heap_slots + VIEW_PAST
}

/// The buffer family's first slot of the views over title memory (flatviews.rs; the shaders' `mem_base`
/// user word): after the reserve slot and the view count.
pub const fn flat_base(heap_slots: u32) -> u32 {
    view_past_slot(heap_slots) + 1
}

/// Whether `index` of set-0 binding `binding`, of `count` slots ([`desc_counts`]), is a family's reserve
/// slot, which stays null: the image family's last slot, and in the buffer family the slot past the
/// title's views and its raw twin (the binding's last slot).
pub fn is_reserve(binding: u32, index: u32, count: u32) -> bool {
    let last = count.wrapping_sub(1);
    index == last || (binding == 1 && last >= crate::RAW_TWIN && index == last - crate::RAW_TWIN)
}

/// One set-0 binding: the descriptor types its mutable slots may hold.
fn mutable_binding(binding: u32, count: u32) -> vk::DescriptorSetLayoutBinding<'static> {
    // (MUTABLE_EXT is absent from the Vulkan 1.3.281 headers ash 0.38.0 is made from; the value is
    // fixed in the registry and the structs are there.)
    const MUTABLE_EXT: vk::DescriptorType = vk::DescriptorType::from_raw(1000351000);
    vk::DescriptorSetLayoutBinding::default().binding(binding).descriptor_type(MUTABLE_EXT).descriptor_count(count).stage_flags(vk::ShaderStageFlags::ALL)
}

/// Makes the layout for a heap of `heap_slots` view slots ([`HEAP_SLOTS`]; any other count is refused).
pub fn make(d: &Dev, heap_slots: u32) -> Result<Layout, String> {
    if heap_slots != HEAP_SLOTS {
        return Err(format!(
            "heap slots {heap_slots}, not {HEAP_SLOTS} (deliberately unhandled: translated shaders clamp view \
             indices to slot HEAP_SLOTS, the reserve of exactly that heap)"
        ));
    }
    if !d.mutable {
        return Err("the descriptor layout makes one mutable array per descriptor family (layout.rs), which needs \
                    VK_EXT_mutable_descriptor_type and its feature on the device"
            .into());
    }
    let e = |x: vk::Result| format!("vulkan: {x}");
    // (MUTABLE_EXT is absent from the Vulkan 1.3.281 headers ash 0.38.0 is made from; the value is
    // fixed in the registry and the structs are there.)
    let images = [vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::STORAGE_IMAGE];
    let buffers = [vk::DescriptorType::UNIFORM_TEXEL_BUFFER, vk::DescriptorType::STORAGE_TEXEL_BUFFER, vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::UNIFORM_BUFFER];
    let counts = desc_counts(heap_slots);
    let lists = [
        vk::MutableDescriptorTypeListEXT::default().descriptor_types(&images),
        vk::MutableDescriptorTypeListEXT::default().descriptor_types(&buffers),
    ];
    let mut mci = vk::MutableDescriptorTypeCreateInfoEXT::default().mutable_descriptor_type_lists(&lists);
    let bindings = [mutable_binding(IMAGE_BINDING, counts[0]), mutable_binding(BUFFER_BINDING, counts[1])];
    // SAFETY: plain object creation on a live device; the create infos outlive the calls.
    unsafe {
        let set0 = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT)
            .bindings(&bindings)
            .push_next(&mut mci);
        let l0 = d.dev.create_descriptor_set_layout(&set0, None).map_err(e)?;
        let b1 = [vk::DescriptorSetLayoutBinding::default().binding(0).descriptor_type(vk::DescriptorType::SAMPLER).descriptor_count(2048).stage_flags(vk::ShaderStageFlags::ALL)];
        let l1 = d.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().flags(vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT).bindings(&b1), None).map_err(e)?;
        let sets = [l0, l1];
        let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::ALL).offset(0).size(256)];
        let pipe = d.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sets).push_constant_ranges(&push), None).map_err(e)?;
        Ok(Layout { sets, pipe })
    }
}

/// How many set-2 static samplers a pipeline's stages declare: the largest count any stage has,
/// capped at the nine slots the shader interface has (`s0..s8`). A pipeline whose shaders declare
/// none gets none, not the nine default samplers it used to get.
pub fn sampler_slots(counts: impl IntoIterator<Item = u32>) -> usize {
    counts.into_iter().max().unwrap_or(0).min(9) as usize
}

/// The layout of one pipeline: sets 0 and 1 of [`make`] plus set 2 with its static samplers
/// (`descs[i]` = s`i` as its shaders declare it, `None` = the default sampler). Returns the layout
/// and set 2's layout (the caller destroys both with the pipeline).
pub fn with_samplers(d: &Dev, sets: [vk::DescriptorSetLayout; 2], descs: &[Option<SamplerDesc>]) -> Result<(vk::PipelineLayout, vk::DescriptorSetLayout), String> {
    let e = |x: vk::Result| format!("vulkan: {x}");
    let mut samplers = vec![];
    for q in descs {
        samplers.push(sampler(d, q.as_ref())?);
    }
    let b2: Vec<_> = (0..descs.len())
        .map(|i| vk::DescriptorSetLayoutBinding::default().binding(i as u32).descriptor_type(vk::DescriptorType::SAMPLER).stage_flags(vk::ShaderStageFlags::ALL).immutable_samplers(std::slice::from_ref(&samplers[i])))
        .collect();
    // SAFETY: plain object creation on a live device; the create infos and samplers outlive the calls.
    unsafe {
        // The recorder binds set 2's embedded samplers for every pipeline (tape.rs), which needs the flag even
        // when set 2 is empty; an empty layout with it is valid.
        let l2 = d.dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().flags(vk::DescriptorSetLayoutCreateFlags::DESCRIPTOR_BUFFER_EXT | vk::DescriptorSetLayoutCreateFlags::EMBEDDED_IMMUTABLE_SAMPLERS_EXT).bindings(&b2), None).map_err(e)?;
        let layouts = [sets[0], sets[1], l2];
        let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::ALL).offset(0).size(256)];
        let pl = d.dev.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts).push_constant_ranges(&push), None).map_err(e)?;
        Ok((pl, l2))
    }
}

/// A D3D12 sampler (static description or heap sampler) as a Vulkan sampler: the device's one for
/// that description (`Dev::samplers`; a device may allow as few as 4,000 at a time).
pub fn sampler(d: &Dev, q: Option<&SamplerDesc>) -> Result<vk::Sampler, String> {
    let dflt = SamplerDesc { filter: 0x15, address: [3, 3, 3], bias: 0.0, aniso: 1, cmp: 1, border: 0, border_rgba: None, min_lod: 0.0, max_lod: 1000.0 };
    let q = viewdesc::sanitise_sampler(&q.copied().unwrap_or(dflt), d.limits.max_sampler_lod_bias);
    let mut made = umem::lockwait::lock(&d.samplers).unwrap_or_else(|e| e.into_inner());
    let key = format!("{q:?}");
    if let Some(&s) = made.get(&key) {
        return Ok(s);
    }
    let lin = |b: bool| if b { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
    let addr = |a: u32| match a {
        1 => vk::SamplerAddressMode::REPEAT,
        2 => vk::SamplerAddressMode::MIRRORED_REPEAT,
        4 => vk::SamplerAddressMode::CLAMP_TO_BORDER,
        5 => vk::SamplerAddressMode::MIRROR_CLAMP_TO_EDGE,
        3 => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        _ => {
            umem::loud::fail("sampler address mode outside D3D12's set (CLAMP assumed)", || format!("vkback: D3D12_TEXTURE_ADDRESS_MODE {a}"));
            vk::SamplerAddressMode::CLAMP_TO_EDGE
        }
    };
    let f = q.filter;
    // D3D12_FILTER_ANISOTROPIC (0x55) and MIN_MAG_ANISOTROPIC_MIP_POINT (0x54), with their
    // comparison and min/max forms: the anisotropic bit.
    let aniso = f & 0x40 != 0;
    let cmp = f & 0x180 == 0x80;
    let reduction = match f & 0x180 {
        0x100 => Some(vk::SamplerReductionMode::MIN),
        0x180 => Some(vk::SamplerReductionMode::MAX),
        _ => None,
    };
    let mut ci = vk::SamplerCreateInfo::default()
        .mag_filter(lin(f & 4 != 0))
        .min_filter(lin(f & 0x10 != 0))
        .mipmap_mode(if f & 1 != 0 { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST })
        .address_mode_u(addr(q.address[0]))
        .address_mode_v(addr(q.address[1]))
        .address_mode_w(addr(q.address[2]))
        .mip_lod_bias(q.bias)
        .anisotropy_enable(aniso && q.aniso > 1)
        .max_anisotropy(q.aniso.clamp(1, 16) as f32)
        .compare_enable(cmp)
        .compare_op(vk::CompareOp::from_raw(q.cmp.saturating_sub(1).min(7) as i32))
        .min_lod(q.min_lod)
        .max_lod(q.max_lod);
    let (border, custom) = match viewdesc::border_color(&q, d.custom_border) {
        (_, Some(_)) if !viewdesc::custom_border_room() => (vk::BorderColor::FLOAT_TRANSPARENT_BLACK, None),
        b => b,
    };
    ci = ci.border_color(border);
    let mut cbc = vk::SamplerCustomBorderColorCreateInfoEXT::default().custom_border_color(vk::ClearColorValue { float32: custom.unwrap_or_default() });
    if custom.is_some() {
        ci = ci.push_next(&mut cbc);
    }
    let mut red = vk::SamplerReductionModeCreateInfo::default();
    if let Some(r) = reduction {
        red = red.reduction_mode(r);
        ci = ci.push_next(&mut red);
    }
    // SAFETY: plain object creation; the chained structs outlive the call.
    let s = unsafe { d.dev.create_sampler(&ci, None) }.map_err(|e| format!("sampler: {e}"))?;
    made.insert(key, s);
    Ok(s)
}

#[cfg(test)]
mod sampler_slot_tests {
    use super::sampler_slots;

    /// Every stage's count is considered (a vertex shader may declare fewer than the pixel
    /// shader), and the nine slots of the shader interface are the cap.
    #[test]
    fn the_largest_stage_count_decides() {
        assert_eq!(sampler_slots([]), 0);
        assert_eq!(sampler_slots([0]), 0);
        assert_eq!(sampler_slots([0, 2, 1]), 2);
        assert_eq!(sampler_slots([3, 12]), 9);
    }

    /// On the card: a description met again is the same sampler, another one is not.
    #[test]
    #[ignore = "GPU"]
    fn one_sampler_a_description() {
        let d = crate::dev::Dev::new().expect("device");
        let q = crate::shader::SamplerDesc { filter: 0x15, address: [1, 1, 1], bias: 0.0, aniso: 1, cmp: 1, border: 0, border_rgba: None, min_lod: 0.0, max_lod: 4.0 };
        let (a, b) = (super::sampler(&d, Some(&q)).unwrap(), super::sampler(&d, Some(&q)).unwrap());
        assert_eq!(a, b);
        assert_ne!(super::sampler(&d, None).unwrap(), a);
        assert_eq!(d.samplers.lock().unwrap().len(), 2);
        d.destroy_samplers();
    }
}

#[cfg(test)]
mod desc_count_tests {
    use super::{desc_counts, HEAP_SLOTS};

    /// Each family keeps one null-filled reserve slot past the title's views; the buffer family's
    /// raw twins start above both and keep the one past them reserved.
    #[test]
    fn the_families_keep_a_reserve_slot_past_the_titles() {
        let typed = HEAP_SLOTS + 1;
        let twin = typed + crate::RAW_TWIN;
        assert_eq!(desc_counts(HEAP_SLOTS), [typed, twin]);
        assert!(typed <= crate::RAW_TWIN, "the family slots and their reserve slots stay below the raw twins");
    }

    /// The reserve slots (the clamp's targets) and vkback's own slots past them: the image family's last
    /// slot; in the buffer family the slot past the title's views, then the view count and the views over
    /// title memory, all below the raw twins, and the last twin slot.
    #[test]
    fn reserve_and_host_slots_lie_where_the_translator_clamps() {
        use victory_shader::emit as e;
        assert_eq!(HEAP_SLOTS, e::VKBACK_HEAP_SLOTS);
        assert_eq!(crate::RAW_TWIN, e::VKBACK_RAW_VIEWS);
        let counts = desc_counts(HEAP_SLOTS);
        assert!(super::is_reserve(0, HEAP_SLOTS, counts[0]));
        assert!(super::is_reserve(1, HEAP_SLOTS, counts[1]));
        assert!(super::is_reserve(1, e::VKBACK_RAW_VIEWS | HEAP_SLOTS, counts[1]), "the twin clamp's target");
        assert_eq!(e::VKBACK_RAW_VIEWS | HEAP_SLOTS, counts[1] - 1, "the buffer family's last slot");
        for i in [0, HEAP_SLOTS - 1, super::view_past_slot(HEAP_SLOTS), super::flat_base(HEAP_SLOTS), crate::RAW_TWIN, crate::RAW_TWIN + HEAP_SLOTS - 1] {
            assert!(!super::is_reserve(1, i, counts[1]), "slot {i} is no reserve");
        }
        assert!(!super::is_reserve(0, HEAP_SLOTS - 1, counts[0]));
        assert_eq!(super::VIEW_PAST, e::VIEW_PAST);
        assert_eq!(super::view_past_slot(HEAP_SLOTS), HEAP_SLOTS + e::VIEW_PAST);
        assert!(super::view_past_slot(HEAP_SLOTS) > HEAP_SLOTS && super::flat_base(HEAP_SLOTS) > super::view_past_slot(HEAP_SLOTS));
        assert!(super::flat_base(HEAP_SLOTS) + crate::flatviews::SLOTS <= crate::RAW_TWIN);
    }

    #[test]
    fn stride_check_allows_padding_and_order_but_catches_wider_strides() {
        let counts = desc_counts(HEAP_SLOTS);
        let dsz = [32, 16];
        let b1 = u64::from(counts[0]) * dsz[0];
        let size0 = b1 + u64::from(counts[1]) * dsz[1];
        // Exact, padded between the bindings and at the end, and in the other order: all valid.
        assert!(super::check_strides(counts, &[0, b1], size0, dsz).is_ok());
        assert!(super::check_strides(counts, &[0, b1 + 64], size0 + 64 + 48, dsz).is_ok());
        let b0 = u64::from(counts[1]) * dsz[1];
        assert!(super::check_strides(counts, &[b0, 0], b0 + b1, dsz).is_ok());
        // A small heap whose layout size the driver rounds up (heap_slots not a multiple of 4).
        let small = desc_counts(5);
        let sb1 = u64::from(small[0]) * 32;
        assert!(super::check_strides(small, &[0, sb1], (sb1 + u64::from(small[1]) * 16).next_multiple_of(64), dsz).is_ok());
        // A wider stride than dsz in either binding, too little room, overlap, or a missing offset: refused.
        assert!(super::check_strides(counts, &[0, b1 + u64::from(counts[0]) * 16], size0 + u64::from(counts[0]) * 16, dsz).is_err());
        assert!(super::check_strides(counts, &[0, b1], size0 + u64::from(counts[1]) * 16, dsz).is_err());
        assert!(super::check_strides(counts, &[0, b1 - 32], size0, dsz).is_err());
        assert!(super::check_strides(counts, &[0, b1], size0 - 16, dsz).is_err());
        assert!(super::check_strides(counts, &[0], size0, dsz).is_err());
    }
}
