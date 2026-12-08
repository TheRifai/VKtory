//! CopyResourceX's console flags word in `copy_resource` (issue #77; Fable ruling 2026-12-07, after
//! Neon's review). The list stage forwards a CopyResourceX only when its flags are nonzero
//! (live/liststage.rs `check_x_flags`), and live.rs hands them to the plain CopyResource after it.
//!
//! One case is accepted, as a counted note: flags 0x10 on a depth resource copied onto itself.
//! Evidence (docs/learnings/loud-fail.md "CopyResourceX flags 0x10"): in the owner's prison play
//! session (T95-owner-play-prison) every such call named the 2560x1440 D32_SFLOAT_S8_UINT depth buffer
//! as both source and destination, once a frame in bursts of ~60 frames from the moment the opening
//! cutscene handed control over, and the counts of "flags 0x10" and "CopyResource onto itself" were
//! equal in all eight stats windows (57 ... 264). A copy with one resource on both sides moves no texel,
//! so plane, format, tiling or readback meanings of the bit do not apply to it; the console's reason is
//! most likely an in-place rebuild of the depth buffer's hidden metadata (Hi-Z) after compute shaders
//! wrote depth, which on Vulkan the driver keeps itself. The bit's console name is not public, so 0x10
//! is accepted only in that exact shape: every other nonzero value (or 0x10 on two resources, or on a
//! colour resource) stays the rule-32 error, now with both resources' format and size.
//! The Vulkan calls are those of today (the self-copy was skipped before too, loudly).

/// The one accepted flag value (in the shape above).
pub(crate) const DEPTH_SELF_COPY: u32 = 0x10;

/// What `copy_resource` does with a CopyResourceX's flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XFlags {
    /// No flags (the plain call, or a CopyResourceX with 0, which the list stage drops).
    Plain,
    /// The accepted case: note it, nothing to copy.
    DepthSelfCopy,
    /// Anything else: the rule-32 error, then the copy as without flags.
    Undecoded,
}

/// `same`: source = destination; `depth`: the destination is a depth resource.
pub(crate) fn classify(flags: u32, same: bool, depth: bool) -> XFlags {
    match flags {
        0 => XFlags::Plain,
        DEPTH_SELF_COPY if same && depth => XFlags::DepthSelfCopy,
        _ => XFlags::Undecoded,
    }
}

/// A resource for the loud line: an image's size, layers, levels and format, a buffer's size, or that it
/// is unknown to the backend.
fn desc(img: Option<crate::Img>, buf_size: Option<u64>) -> String {
    match (img, buf_size) {
        (Some(i), _) => format!("{}x{} x{} mips {} {:?}{}", i.desc.width, i.desc.height, i.layers, i.mips, i.fmt, if i.depth { " depth" } else { "" }),
        (None, Some(n)) => format!("buffer {n} bytes"),
        (None, None) => "unknown".into(),
    }
}

impl crate::VulkanBackend {
    /// In `copy_resource` after both images are made: true when there is nothing to copy, either the
    /// accepted console case or a copy onto itself (loud). Else false, and the copy goes ahead.
    pub(crate) fn copy_needs_nothing(&mut self, dst: u64, src: u64, flags: u32) -> bool {
        if flags != 0 && self.copy_x_flags(dst, src, flags) {
            return true;
        }
        if dst == src {
            // D3D12 requires two different resources; a copy onto itself leaves the bytes as they were, so skipping it is the
            // console's result (Vulkan rejects the overlap, VUID-vkCmdCopyImage-pRegions-00124). Loud: the title broke the rule.
            self.fail("CopyResource onto itself (skipped: the result is unchanged bytes)", || format!("{dst:#x}"));
            return true;
        }
        false
    }

    /// The flags of a CopyResourceX: true when the call is done (the accepted case).
    fn copy_x_flags(&mut self, dst: u64, src: u64, flags: u32) -> bool {
        let (d, s) = (self.images.get(&dst).copied(), self.images.get(&src).copied());
        // Plain values only; the text is made when a line is printed (the note runs once a frame in bursts).
        let (dn, sn) = (self.buffers.get(&dst).map(|&(_, n)| n), self.buffers.get(&src).map(|&(_, n)| n));
        match classify(flags, dst == src, d.is_some_and(|i| i.depth)) {
            XFlags::Plain => false,
            XFlags::DepthSelfCopy => {
                self.note("depth copied onto itself with console flag 0x10: metadata rebuild in place, nothing to copy", || format!("{dst:#x} {}", desc(d, dn)));
                true
            }
            XFlags::Undecoded => {
                self.fail("console flags of a list call not decoded (nonzero)", || format!("CopyResourceX flags {flags:#x}: dst {dst:#x} {}, src {src:#x} {}", desc(d, dn), desc(s, sn)));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_0x10_on_a_depth_self_copy_is_accepted() {
        assert_eq!(classify(0, true, true), XFlags::Plain);
        assert_eq!(classify(0, false, false), XFlags::Plain);
        assert_eq!(classify(0x10, true, true), XFlags::DepthSelfCopy);
        // 0x10 on two resources, or on a colour resource onto itself: still loud.
        assert_eq!(classify(0x10, false, true), XFlags::Undecoded);
        assert_eq!(classify(0x10, true, false), XFlags::Undecoded);
        // Any other value, with 0x10 or without, in any shape: still loud.
        for f in [0x20, 0x1, 0x11, 0x30, 0x8000_0000, u32::MAX] {
            for (same, depth) in [(true, true), (true, false), (false, true), (false, false)] {
                assert_eq!(classify(f, same, depth), XFlags::Undecoded, "{f:#x} {same} {depth}");
            }
        }
    }

    #[test]
    fn desc_names_an_image_a_buffer_or_unknown() {
        use ash::vk;
        use frame::d3d::ResourceDesc;
        let rd = ResourceDesc { dimension: 3, alignment: 0, width: 2560, height: 1440, depth_or_array: 1, mips: 1, format: 0, samples: 1, quality: 0, layout: 0, flags: 0 };
        let img = crate::Img { image: vk::Image::null(), mem: vk::DeviceMemory::null(), desc: rd, fmt: vk::Format::D32_SFLOAT_S8_UINT, bpp: 8, layers: 1, mips: 1, depth: true, base: 0 };
        assert_eq!(desc(Some(img), None), "2560x1440 x1 mips 1 D32_SFLOAT_S8_UINT depth");
        assert_eq!(desc(None, Some(65536)), "buffer 65536 bytes");
        assert_eq!(desc(None, None), "unknown");
    }
}
