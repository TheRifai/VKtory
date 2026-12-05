//! The title's D3D12 view descriptions as raw words: `#[repr(C)]` mirrors of the d3d12.h structs
//! (AGENTS.md rule 7: word positions come from `offset_of!`, never counted by hand), shared by
//! vkback (`viewdesc.rs`, which decodes them) and victory-gpu (which keys placed-view shapes by
//! them). Each size is checked against the real struct's below; victory-gpu's Windows build also
//! checks them against the windows crate's (`descriptor/range.rs`).
//!
//! Unused bytes: a shader view's union is 8-aligned (`UINT64 FirstElement`), so word 3 is padding;
//! the union is as large as its largest member, so a smaller member leaves words after it; and
//! `D3D12_BUFFER_SRV`/`_UAV` end in 4 bytes of tail padding. D3D12 gives these no meaning, and the
//! title leaves what its stack held there ([`without_padding`]).

use std::mem::{offset_of, size_of};

/// `D3D12_SHADER_RESOURCE_VIEW_DESC`: the union's largest members (`D3D12_BUFFER_SRV`,
/// `D3D12_TEX2D_ARRAY_SRV`) are 24 bytes, its alignment 8 (`UINT64 FirstElement`).
#[repr(C)]
pub struct SrvDesc {
    pub format: u32,
    pub dimension: u32,
    pub mapping: u32,
    pub union: [u64; 3],
}
/// `D3D12_UNORDERED_ACCESS_VIEW_DESC`: the union's largest member is `D3D12_BUFFER_UAV` (32 bytes).
#[repr(C)]
pub struct UavDesc {
    pub format: u32,
    pub dimension: u32,
    pub union: [u64; 4],
}
/// `D3D12_RENDER_TARGET_VIEW_DESC`: union of 16 bytes, 8-aligned (`D3D12_BUFFER_RTV`).
#[repr(C)]
pub struct RtvDesc {
    pub format: u32,
    pub dimension: u32,
    pub union: [u64; 2],
}
/// `D3D12_DEPTH_STENCIL_VIEW_DESC`: union of 12 bytes of `UINT`s, 4-aligned.
#[repr(C)]
pub struct DsvDesc {
    pub format: u32,
    pub dimension: u32,
    pub flags: u32,
    pub union: [u32; 3],
}
/// `D3D12_BUFFER_SRV`.
#[repr(C)]
pub struct BufferSrv {
    pub first: u64,
    pub num: u32,
    pub stride: u32,
    pub flags: u32,
}
/// `D3D12_BUFFER_UAV`.
#[repr(C)]
pub struct BufferUav {
    pub first: u64,
    pub num: u32,
    pub stride: u32,
    pub counter_offset: u64,
    pub flags: u32,
}
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV`.
#[repr(C)]
pub struct StructureSrv {
    pub location: u64,
}
/// `D3D12_TEX1D_SRV`; `D3D12_TEX3D_SRV` and `D3D12_TEXCUBE_SRV` have the same layout.
#[repr(C)]
pub struct Tex1dSrv {
    pub most_detailed: u32,
    pub levels: u32,
    pub min_lod_clamp: f32,
}
/// `D3D12_TEX1D_ARRAY_SRV`; `D3D12_TEXCUBE_ARRAY_SRV` has the same layout.
#[repr(C)]
pub struct Tex1dArraySrv {
    pub most_detailed: u32,
    pub levels: u32,
    pub first_slice: u32,
    pub slices: u32,
    pub min_lod_clamp: f32,
}
/// `D3D12_TEX2D_SRV`.
#[repr(C)]
pub struct Tex2dSrv {
    pub most_detailed: u32,
    pub levels: u32,
    pub plane: u32,
    pub min_lod_clamp: f32,
}
/// `D3D12_TEX2D_ARRAY_SRV`.
#[repr(C)]
pub struct Tex2dArraySrv {
    pub most_detailed: u32,
    pub levels: u32,
    pub first_slice: u32,
    pub slices: u32,
    pub plane: u32,
    pub min_lod_clamp: f32,
}
/// `D3D12_TEX2DMS_SRV` and `D3D12_TEX2DMS_UAV` (`UnusedField_NothingToDefine`).
#[repr(C)]
pub struct Tex2dMs {
    pub unused: u32,
}
/// `D3D12_TEX2DMS_ARRAY_SRV` and `D3D12_TEX2DMS_ARRAY_UAV`.
#[repr(C)]
pub struct Tex2dMsArray {
    pub first_slice: u32,
    pub slices: u32,
}
/// `D3D12_TEX1D_UAV`.
#[repr(C)]
pub struct Tex1dUav {
    pub mip: u32,
}
/// `D3D12_TEX1D_ARRAY_UAV`.
#[repr(C)]
pub struct Tex1dArrayUav {
    pub mip: u32,
    pub first_slice: u32,
    pub slices: u32,
}
/// `D3D12_TEX2D_UAV`.
#[repr(C)]
pub struct Tex2dUav {
    pub mip: u32,
    pub plane: u32,
}
/// `D3D12_TEX2D_ARRAY_UAV`.
#[repr(C)]
pub struct Tex2dArrayUav {
    pub mip: u32,
    pub first_slice: u32,
    pub slices: u32,
    pub plane: u32,
}
/// `D3D12_TEX3D_UAV`.
#[repr(C)]
pub struct Tex3dUav {
    pub mip: u32,
    pub first_w: u32,
    pub w_size: u32,
}

// The real structs' sizes (d3d12.h): a mismatch means a mirror above is wrong.
const _: () = assert!(size_of::<SrvDesc>() == 40 && size_of::<UavDesc>() == 40);
const _: () = assert!(size_of::<RtvDesc>() == 24 && size_of::<DsvDesc>() == 24);
const _: () = assert!(size_of::<BufferSrv>() == 24 && size_of::<BufferUav>() == 32 && size_of::<StructureSrv>() == 8);
const _: () = assert!(size_of::<Tex1dSrv>() == 12 && size_of::<Tex1dArraySrv>() == 20 && size_of::<Tex2dSrv>() == 16 && size_of::<Tex2dArraySrv>() == 24);
const _: () = assert!(size_of::<Tex2dMs>() == 4 && size_of::<Tex2dMsArray>() == 8);
const _: () = assert!(size_of::<Tex1dUav>() == 4 && size_of::<Tex1dArrayUav>() == 12 && size_of::<Tex2dUav>() == 8 && size_of::<Tex2dArrayUav>() == 16 && size_of::<Tex3dUav>() == 12);

/// The end, in bytes, of field `$f` (of type `$ty`) of struct `$t`: its last meaningful byte,
/// without the struct's tail padding (which `size_of` counts).
macro_rules! end_of {
    ($t:ty, $f:ident: $ty:ty) => {
        offset_of!($t, $f) + size_of::<$ty>()
    };
}

/// Bytes of the union member a shader view of dimension `dim` (`D3D12_SRV_DIMENSION`) selects;
/// `None` for a dimension d3d12.h does not define.
fn srv_member(dim: u32) -> Option<usize> {
    Some(match dim {
        1 => end_of!(BufferSrv, flags: u32),
        // TEXTURE1D, TEXTURE3D, TEXTURECUBE
        2 | 8 | 9 => end_of!(Tex1dSrv, min_lod_clamp: f32),
        // TEXTURE1DARRAY, TEXTURECUBEARRAY
        3 | 10 => end_of!(Tex1dArraySrv, min_lod_clamp: f32),
        4 => end_of!(Tex2dSrv, min_lod_clamp: f32),
        5 => end_of!(Tex2dArraySrv, min_lod_clamp: f32),
        6 => end_of!(Tex2dMs, unused: u32),
        7 => end_of!(Tex2dMsArray, slices: u32),
        11 => end_of!(StructureSrv, location: u64),
        _ => return None,
    })
}

/// [`srv_member`] for an unordered view (`D3D12_UAV_DIMENSION`).
fn uav_member(dim: u32) -> Option<usize> {
    Some(match dim {
        1 => end_of!(BufferUav, flags: u32),
        2 => end_of!(Tex1dUav, mip: u32),
        3 => end_of!(Tex1dArrayUav, slices: u32),
        4 => end_of!(Tex2dUav, plane: u32),
        5 => end_of!(Tex2dArrayUav, plane: u32),
        6 => end_of!(Tex2dMs, unused: u32),
        7 => end_of!(Tex2dMsArray, slices: u32),
        8 => end_of!(Tex3dUav, w_size: u32),
        _ => return None,
    })
}

/// A shader (`unordered` false) or unordered view description's ten words with the bytes D3D12
/// gives no meaning zeroed (see the module): only the head (format, dimension, and a shader view's
/// component mapping) and the union member its dimension selects are kept. A dimension d3d12.h
/// does not define keeps every word, as it is.
pub fn without_padding(unordered: bool, words: &[u32; 10]) -> [u32; 10] {
    let (head, union, member) = if unordered {
        (end_of!(UavDesc, dimension: u32), offset_of!(UavDesc, union), uav_member(words[1]))
    } else {
        (end_of!(SrvDesc, mapping: u32), offset_of!(SrvDesc, union), srv_member(words[1]))
    };
    let Some(member) = member else { return *words };
    std::array::from_fn(|i| {
        let at = 4 * i;
        if at < head || (union..union + member).contains(&at) { words[i] } else { 0 }
    })
}

#[cfg(test)]
mod tests {
    use super::without_padding;

    /// The words kept for each dimension: the head and the selected union member.
    #[test]
    fn padding_words_are_zeroed_and_fields_kept() {
        let kept = |unordered: bool, dim: u32| {
            let mut w: [u32; 10] = std::array::from_fn(|i| 0x100 + i as u32);
            w[1] = dim;
            let out = without_padding(unordered, &w);
            (0..10).filter(|&i| out[i] != 0).collect::<Vec<_>>()
        };
        // Shader views: word 3 pads the 8-aligned union (word 4 on).
        assert_eq!(kept(false, 1), [0, 1, 2, 4, 5, 6, 7, 8], "buffer SRV: FirstElement, NumElements, stride, flags; word 9 pads");
        assert_eq!(kept(false, 4), [0, 1, 2, 4, 5, 6, 7], "Texture2D SRV: four words");
        assert_eq!(kept(false, 5), [0, 1, 2, 4, 5, 6, 7, 8, 9], "Texture2DArray SRV: six words");
        assert_eq!(kept(false, 6), [0, 1, 2, 4], "Texture2DMS SRV: its one (unused) field");
        assert_eq!(kept(false, 11), [0, 1, 2, 4, 5], "acceleration structure: its address");
        // Unordered views: no component mapping, the union at word 2.
        assert_eq!(kept(true, 1), [0, 1, 2, 3, 4, 5, 6, 7, 8], "buffer UAV: up to the flags; word 9 pads");
        assert_eq!(kept(true, 4), [0, 1, 2, 3], "Texture2D UAV: mip and plane");
        assert_eq!(kept(true, 8), [0, 1, 2, 3, 4], "Texture3D UAV: mip, first W slice, W size");
        // A dimension d3d12.h does not define: every word as it is.
        assert_eq!(kept(false, 42), (0..10).collect::<Vec<_>>());
        assert_eq!(kept(true, 42), (0..10).collect::<Vec<_>>());
    }
}
