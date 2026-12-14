//! The pipeline graphics-state blob (`GraphicsState::to_bytes` /
//! `from_bytes`, `pipeline/host.rs` on the capture branch): plain D3D12
//! descriptions as bytes, in this order: blend desc (328), sample mask (4),
//! rasterizer (44), depth-stencil (52), input element count (u32), each as
//! name length (u32) + name + `D3D12_INPUT_ELEMENT_DESC` (32, name pointer
//! zeroed), strip cut (u32), topology type (u32), render target formats
//! (8 x u32 + count u32), depth format (u32), sample desc (2 x u32), then
//! `DepthBoundsTestEnable` (u32, from subobject 21 `DEPTH_STENCIL1`), then the title's own
//! render target formats (8 x u32 + count u32) and depth format (u32).
//!
//! The formats in the middle are the PE side's host formats: victory-gpu `pc_format` (D16S8,
//! 118-120, becomes D24S8, 45-47) and `target_format` (86/115 -> 28, 67 -> 10 on a host that
//! cannot render to them). vkback makes its images in the title's formats, so `rt_formats`,
//! `rt_count` and `depth_format` are the title's own; the host ones are not kept. Older recordings:
//! without the depth bounds flag it reads as `false`; without the title's formats the host ones
//! stand in.

use crate::rd::*;

/// D3D12_SIMULTANEOUS_RENDER_TARGET_COUNT is 8 (d3d12.h).
const RENDER_TARGETS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsStateError {
    Malformed,
    RenderTargetCount(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtBlend {
    pub blend_enable: bool,
    pub logic_enable: bool,
    pub src: u32,
    pub dst: u32,
    pub op: u32,
    pub src_alpha: u32,
    pub dst_alpha: u32,
    pub op_alpha: u32,
    pub logic_op: u32,
    pub write_mask: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputElement {
    pub name: String,
    pub semantic_index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub class: u32,
    pub step_rate: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphicsState {
    pub alpha_to_coverage: bool,
    pub independent_blend: bool,
    pub blend: [RtBlend; RENDER_TARGETS],
    pub sample_mask: u32,
    /// Fill, cull, front-ccw, bias, bias clamp, slope bias, depth clip,
    /// multisample, aa line, forced samples, conservative raster.
    pub fill_mode: u32,
    pub cull_mode: u32,
    pub front_ccw: bool,
    pub depth_bias: i32,
    pub depth_bias_clamp: f32,
    pub slope_scaled_bias: f32,
    pub depth_clip: bool,
    pub multisample: bool,
    pub aa_lines: bool,
    pub forced_samples: u32,
    pub conservative: u32,
    pub depth_enable: bool,
    pub depth_write_mask: u32,
    pub depth_func: u32,
    /// `D3D12_DEPTH_STENCIL_DESC1::DepthBoundsTestEnable`.
    pub depth_bounds: bool,
    pub stencil_enable: bool,
    pub stencil_read_mask: u8,
    pub stencil_write_mask: u8,
    /// Per face (front, back): fail, depth fail, pass, func.
    pub stencil_faces: [[u32; 4]; 2],
    pub inputs: Vec<InputElement>,
    pub strip_cut: u32,
    /// `D3D12_PRIMITIVE_TOPOLOGY_TYPE`.
    pub topology: u32,
    /// The title's own target formats (the host ones in recordings that lack them).
    pub rt_formats: [u32; RENDER_TARGETS],
    /// The count of the same record as `rt_formats`.
    pub rt_count: u32,
    /// The title's own depth format (the host one in recordings that lack it).
    pub depth_format: u32,
    pub samples: u32,
    pub sample_quality: u32,
}

/// `D3D12_RT_FORMAT_ARRAY`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtFormatArray {
    formats: [u32; RENDER_TARGETS],
    count: u32,
}

/// The part after the input elements that every recording has: `D3D12_INDEX_BUFFER_STRIP_CUT_VALUE`,
/// `D3D12_PRIMITIVE_TOPOLOGY_TYPE`, the host target formats, the host depth format, `DXGI_SAMPLE_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FixedTail {
    strip_cut: u32,
    topology: u32,
    targets: RtFormatArray,
    depth_format: u32,
    samples: [u32; 2],
}

/// The tail with what later recordings append: the depth bounds flag, then the title's own target
/// and depth formats.
struct Tail {
    fixed: FixedTail,
    depth_bounds: bool,
    title: Option<(RtFormatArray, u32)>,
}

impl Tail {
    fn read(b: &[u8]) -> Option<Tail> {
        fn pod<T: Copy + Default>(b: &[u8]) -> Option<T> {
            let b = b.get(..size_of::<T>())?;
            let mut v = T::default();
            // SAFETY: T is a repr(C) struct of u32s: every byte pattern is a value.
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), (&raw mut v).cast::<u8>(), size_of::<T>()) };
            Some(v)
        }
        const FIXED: usize = size_of::<FixedTail>();
        const BOUNDS: usize = FIXED + 4;
        const TITLE: usize = BOUNDS + size_of::<RtFormatArray>() + 4;
        let fixed = pod::<FixedTail>(b)?;
        let (depth_bounds, title) = match b.len() {
            FIXED => (false, None),
            BOUNDS => (pod::<u32>(&b[FIXED..])? != 0, None),
            TITLE => (pod::<u32>(&b[FIXED..])? != 0, Some((pod::<RtFormatArray>(&b[BOUNDS..])?, pod::<u32>(&b[TITLE - 4..])?))),
            _ => return None,
        };
        Some(Tail { fixed, depth_bounds, title })
    }
}

/// `D3D12_RENDER_TARGET_BLEND_DESC`: two flags, the colour and alpha factors and operations, the logic operation, then
/// the write mask, a byte.
#[repr(C)]
struct TargetBlend {
    words: [u32; 9],
    write_mask: u8,
}

/// `D3D12_DEPTH_STENCIL_DESC`: the depth test and the stencil enable, the masks, a byte each, the two faces.
#[repr(C)]
struct DepthStencil {
    words: [u32; 4],
    read_mask: u8,
    write_mask: u8,
    faces: [[u32; 4]; 2],
}

/// The part before the input elements: `D3D12_BLEND_DESC`, the sample mask, `D3D12_RASTERIZER_DESC`, the depth and
/// stencil state, the count of input elements.
#[repr(C)]
struct Head {
    blend_flags: [u32; 2],
    targets: [TargetBlend; RENDER_TARGETS],
    sample_mask: u32,
    rasterizer: [u32; 11],
    depth: DepthStencil,
    inputs: u32,
}

/// The bytes of [`Head`] that no field has: 3 after each target's write mask, 2 after the stencil masks.
fn padding() -> impl Iterator<Item = std::ops::Range<usize>> {
    use std::mem::offset_of;
    let after = |at, byte, end| at + byte + 1..at + end;
    (0..RENDER_TARGETS)
        .map(move |t| after(offset_of!(Head, targets) + t * size_of::<TargetBlend>(), offset_of!(TargetBlend, write_mask), size_of::<TargetBlend>()))
        .chain(std::iter::once(after(offset_of!(Head, depth), offset_of!(DepthStencil, write_mask), offset_of!(DepthStencil, faces))))
}

/// Clears the padding in a state blob. The title fills its descriptions on its stack, so a recording holds whatever was
/// there, and a blob named by its bytes gets a new name at each run. [`GraphicsState::parse`] reads none of these bytes
/// (tested byte by byte below). A blob too short to parse stays as it is. Other bytes `parse` skips are left alone, they
/// are the same in every run: an input element's name pointer (sent as null) and the host formats of a blob that has
/// the title's.
pub fn clear_padding(b: &mut [u8]) {
    if b.len() >= size_of::<Head>() {
        padding().for_each(|r| b[r].fill(0));
    }
}

impl GraphicsState {
    pub fn parse(b: &[u8]) -> Result<GraphicsState, GraphicsStateError> {
        use std::mem::offset_of;
        use GraphicsStateError::{Malformed, RenderTargetCount};

        if b.len() < size_of::<Head>() {
            return Err(Malformed);
        }
        let mut blend = [RtBlend {
            blend_enable: false,
            logic_enable: false,
            src: 0,
            dst: 0,
            op: 0,
            src_alpha: 0,
            dst_alpha: 0,
            op_alpha: 0,
            logic_op: 0,
            write_mask: 0,
        }; RENDER_TARGETS];
        for (i, rt) in blend.iter_mut().enumerate() {
            let o = 8 + 40 * i;
            *rt = RtBlend {
                blend_enable: u32_at(b, o) != 0,
                logic_enable: u32_at(b, o + 4) != 0,
                src: u32_at(b, o + 8),
                dst: u32_at(b, o + 12),
                op: u32_at(b, o + 16),
                src_alpha: u32_at(b, o + 20),
                dst_alpha: u32_at(b, o + 24),
                op_alpha: u32_at(b, o + 28),
                logic_op: u32_at(b, o + 32),
                write_mask: b[o + 36],
            };
        }
        let sample_mask = u32_at(b, offset_of!(Head, sample_mask));
        let (r, d) = (offset_of!(Head, rasterizer), offset_of!(Head, depth));
        let n = u32_at(b, offset_of!(Head, inputs)) as usize;
        let mut at = size_of::<Head>();
        if n > 64 {
            return Err(Malformed);
        }
        let mut inputs = Vec::with_capacity(n);
        for _ in 0..n {
            let len = u32_at(b, at) as usize;
            at += 4;
            let name = String::from_utf8_lossy(b.get(at..at + len).ok_or(Malformed)?).into_owned();
            at += len;
            let e = b.get(at..at + 32).ok_or(Malformed)?;
            at += 32;
            inputs.push(InputElement {
                name,
                semantic_index: u32_at(e, 8),
                format: u32_at(e, 12),
                slot: u32_at(e, 16),
                offset: u32_at(e, 20),
                class: u32_at(e, 24),
                step_rate: u32_at(e, 28),
            });
        }
        let tail = b.get(at..).and_then(Tail::read).ok_or(Malformed)?;
        for targets in std::iter::once(tail.fixed.targets).chain(tail.title.map(|(targets, _)| targets)) {
            if targets.count as usize > targets.formats.len() {
                return Err(RenderTargetCount(targets.count));
            }
        }
        // The count comes from the same record as the formats it counts (#76).
        let (targets, depth_format) = match tail.title {
            Some(t) => t,
            None => (tail.fixed.targets, tail.fixed.depth_format),
        };
        let face = |o: usize| [u32_at(b, d + o), u32_at(b, d + o + 4), u32_at(b, d + o + 8), u32_at(b, d + o + 12)];
        Ok(GraphicsState {
            alpha_to_coverage: u32_at(b, 0) != 0,
            independent_blend: u32_at(b, 4) != 0,
            blend,
            sample_mask,
            fill_mode: u32_at(b, r),
            cull_mode: u32_at(b, r + 4),
            front_ccw: u32_at(b, r + 8) != 0,
            depth_bias: i32_at(b, r + 12),
            depth_bias_clamp: f32_at(b, r + 16),
            slope_scaled_bias: f32_at(b, r + 20),
            depth_clip: u32_at(b, r + 24) != 0,
            multisample: u32_at(b, r + 28) != 0,
            aa_lines: u32_at(b, r + 32) != 0,
            forced_samples: u32_at(b, r + 36),
            conservative: u32_at(b, r + 40),
            depth_enable: u32_at(b, d) != 0,
            depth_write_mask: u32_at(b, d + 4),
            depth_func: u32_at(b, d + 8),
            depth_bounds: tail.depth_bounds,
            stencil_enable: u32_at(b, d + 12) != 0,
            stencil_read_mask: b[d + 16],
            stencil_write_mask: b[d + 17],
            stencil_faces: [face(20), face(36)],
            inputs,
            strip_cut: tail.fixed.strip_cut,
            topology: tail.fixed.topology,
            rt_formats: targets.formats,
            rt_count: targets.count,
            depth_format,
            samples: tail.fixed.samples[0],
            sample_quality: tail.fixed.samples[1],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The PE side's blob (victory-gpu pipeline/host.rs `GraphicsState::to_bytes`) with no input
    /// elements: a D16S8 depth target (118, sent as D24S8 45) and a B5G5R5A1 target (86, sent as its
    /// stand-in 28).
    fn blob() -> Vec<u8> {
        let mut b = vec![0u8; 328 + 4 + 44 + 52 + 4];
        let w = |b: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|v| b.extend_from_slice(&v.to_le_bytes()));
        w(&mut b, &[0, 3]);
        w(&mut b, &[28, 10, 0, 0, 0, 0, 0, 0, 2, 45, 1, 0]);
        w(&mut b, &[1]);
        w(&mut b, &[86, 10, 0, 0, 0, 0, 0, 0, 2, 118]);
        b
    }

    /// `blob` with one input element, every byte of it set to something `parse` takes.
    fn full_blob() -> Vec<u8> {
        let mut b = blob();
        let tail = b.split_off(size_of::<Head>());
        b[std::mem::offset_of!(Head, inputs)] = 1;
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(b"POSITION");
        b.extend_from_slice(&[0; 8]);
        [0u32, 6, 0, 12, 0, 0].iter().for_each(|v| b.extend_from_slice(&v.to_le_bytes()));
        b.extend_from_slice(&tail);
        b
    }

    /// The one rule of `clear_padding`, byte by byte: a byte it clears changes nothing `parse` gives, and a byte
    /// `parse` reads is never cleared, so it still tells two states apart.
    #[test]
    fn padding_is_cleared_and_no_byte_that_is_read() {
        let base = full_blob();
        let parsed = GraphicsState::parse(&base).unwrap();
        let mut clean = base.clone();
        clear_padding(&mut clean);
        assert_eq!(GraphicsState::parse(&clean).as_ref(), Ok(&parsed));
        let mut cleared = vec![];
        for i in 0..base.len() {
            let mut all = true;
            for bit in [0x01u8, 0x80] {
                let mut b = base.clone();
                b[i] ^= bit;
                let read = GraphicsState::parse(&b).as_ref() != Ok(&parsed);
                let mut c = b.clone();
                clear_padding(&mut c);
                assert!(!read || c != clean, "byte {i} is read and was cleared");
                assert_eq!(GraphicsState::parse(&c), GraphicsState::parse(&b), "byte {i}: clearing changed the state");
                all &= c == clean;
            }
            if all {
                cleared.push(i);
            }
        }
        // d3d12.h: a 40-byte target with its write mask at 36, after two flags; the depth state at 376, its masks at 16 and 17.
        let want: Vec<usize> = (0..8).flat_map(|t| 8 + 40 * t + 37..8 + 40 * t + 40).chain(394..396).collect();
        assert_eq!(cleared, want);
    }

    #[test]
    fn a_blob_too_short_to_parse_is_left_alone() {
        let b = vec![0xffu8; size_of::<Head>() - 1];
        let mut c = b.clone();
        clear_padding(&mut c);
        assert_eq!(c, b);
        clear_padding(&mut []);
    }

    #[test]
    fn the_tail_layout_is_d3d12s() {
        assert_eq!((size_of::<RtFormatArray>(), size_of::<FixedTail>()), (36, 56));
        assert_eq!(std::mem::offset_of!(FixedTail, depth_format), 44);
    }

    #[test]
    fn title_formats_win_and_old_recordings_still_decode() {
        let b = blob();
        let g = GraphicsState::parse(&b).unwrap();
        assert_eq!((g.rt_count, g.rt_formats[..2].to_vec(), g.depth_format), (2, vec![86, 10], 118));
        assert_eq!((g.topology, g.samples), (3, 1));
        assert!(g.depth_bounds);
        // Before the title's formats were sent: the host ones stand for both.
        let old = GraphicsState::parse(&b[..b.len() - 40]).unwrap();
        assert!(old.depth_bounds);
        assert_eq!((old.rt_formats[0], old.depth_format), (28, 45));
        // Before the depth bounds flag.
        let older = GraphicsState::parse(&b[..b.len() - 44]).unwrap();
        assert!(!older.depth_bounds);
        assert_eq!((older.rt_formats[0], older.depth_format), (28, 45));
        assert_eq!(GraphicsState::parse(&b[..b.len() - 2]), Err(GraphicsStateError::Malformed), "a torn tail");
    }

    #[test]
    fn the_count_comes_from_the_record_of_the_formats() {
        let mut b = blob();
        let title_count = b.len() - 8;
        let host_count = b.len() - 44 - size_of::<FixedTail>() + std::mem::offset_of!(FixedTail, targets.count);
        b[title_count..title_count + 4].copy_from_slice(&1u32.to_le_bytes());
        let g = GraphicsState::parse(&b).unwrap();
        assert_eq!((g.rt_count, g.rt_formats[0]), (1, 86), "the title record's count with its formats");
        // Without the title record the host record gives both.
        let old = GraphicsState::parse(&b[..b.len() - 40]).unwrap();
        assert_eq!((old.rt_count, old.rt_formats[0]), (2, 28));
        b[host_count..host_count + 4].copy_from_slice(&3u32.to_le_bytes());
        assert_eq!(GraphicsState::parse(&b).unwrap().rt_count, 1, "the host count is not used beside the title record");
    }

    #[test]
    fn refuses_oversized_render_target_counts_in_all_recording_layouts() {
        let complete = blob();
        let fixed = complete.len() - size_of::<FixedTail>() - 44;
        let host_count = fixed + std::mem::offset_of!(FixedTail, targets.count);
        let title_count = complete.len() - 8;
        for (len, count_at) in [
            (complete.len() - 44, host_count),
            (complete.len() - 40, host_count),
            (complete.len(), host_count),
            (complete.len(), title_count),
        ] {
            let mut b = complete[..len].to_vec();
            for count in [0u32, RENDER_TARGETS as u32] {
                b[host_count..host_count + 4].copy_from_slice(&count.to_le_bytes());
                if len == complete.len() {
                    b[title_count..title_count + 4].copy_from_slice(&count.to_le_bytes());
                }
                assert_eq!(GraphicsState::parse(&b).unwrap().rt_count, count);
            }
            for count in [RENDER_TARGETS as u32 + 1, u32::MAX] {
                b[count_at..count_at + 4].copy_from_slice(&count.to_le_bytes());
                assert_eq!(GraphicsState::parse(&b), Err(GraphicsStateError::RenderTargetCount(count)));
            }
        }
    }
}
