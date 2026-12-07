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

/// A resource for the loud line: size, layers, levels and format, or that it is unknown.
fn desc(i: Option<crate::Img>) -> String {
    i.map_or_else(|| "unknown".into(), |i| format!("{}x{} x{} mips {} {:?}{}", i.desc.width, i.desc.height, i.layers, i.mips, i.fmt, if i.depth { " depth" } else { "" }))
}

impl crate::VulkanBackend {
    /// In `copy_resource` after both images are made: true when the call is done (the accepted case).
    pub(crate) fn copy_x_flags(&mut self, dst: u64, src: u64, flags: u32) -> bool {
        let (d, s) = (self.images.get(&dst).copied(), self.images.get(&src).copied());
        match classify(flags, dst == src, d.is_some_and(|i| i.depth)) {
            XFlags::Plain => false,
            XFlags::DepthSelfCopy => {
                self.note("depth copied onto itself with console flag 0x10: metadata rebuild in place, nothing to copy", || format!("{dst:#x} {}", desc(d)));
                true
            }
            XFlags::Undecoded => {
                self.fail("console flags of a list call not decoded (nonzero)", || format!("CopyResourceX flags {flags:#x}: dst {dst:#x} {}, src {src:#x} {}", desc(d), desc(s)));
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
}
