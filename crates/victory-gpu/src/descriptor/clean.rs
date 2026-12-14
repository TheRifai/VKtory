//! Which words of a placed view's description say something. The title fills the description on its
//! stack and leaves the rest as it was, so the words no field covers hold junk, new each time. A
//! view is told apart by its words (`Views`), so each new junk value was another view: 1,858,112
//! shapes after 30 minutes of standing in the city, 95 % of them by this alone.
//!
//! The words come from `#[repr(C)]` mirrors of the D3D12 structs, checked at compile time against
//! the real ones on Windows. Only `core` is used here: vkback's tests include this file to check that
//! its decoders (`viewdesc`) read a cleaned description as they read the title's.
//!
//! Own implementation. TrinityForever15 (`normal_placed`) and mavis140 (`without_filler`) clear such
//! words at the same place in their forks (GPL-3.0); see CREDITS.md.

use std::mem::{offset_of, size_of};

#[repr(C)]
struct SrvDesc {
    _format: u32,
    _dimension: u32,
    mapping: u32,
    union: [u64; 3],
}
#[repr(C)]
struct UavDesc {
    _format: u32,
    _dimension: u32,
    union: [u64; 4],
}
#[repr(C)]
struct BufferSrv {
    _first: u64,
    _elements: u32,
    _stride: u32,
    flags: u32,
}
/// A 1D, 3D or cube shader view.
#[repr(C)]
struct MipsSrv {
    _first_mip: u32,
    _mips: u32,
    min_lod: f32,
}
/// A 1D array or cube array shader view.
#[repr(C)]
struct MipsArraySrv {
    _first_mip: u32,
    _mips: u32,
    _first_slice: u32,
    _slices: u32,
    min_lod: f32,
}
#[repr(C)]
struct Tex2dSrv {
    _first_mip: u32,
    _mips: u32,
    _plane: u32,
    min_lod: f32,
}
#[repr(C)]
struct Tex2dArraySrv {
    _first_mip: u32,
    _mips: u32,
    _first_slice: u32,
    _slices: u32,
    _plane: u32,
    min_lod: f32,
}
/// A multisampled array, shader or unordered view.
#[repr(C)]
struct SlicesView {
    _first_slice: u32,
    slices: u32,
}
#[repr(C)]
struct StructureSrv {
    location: u64,
}
#[repr(C)]
struct BufferUav {
    _first: u64,
    _elements: u32,
    _stride: u32,
    _counter: u64,
    flags: u32,
}
#[repr(C)]
struct MipUav {
    mip: u32,
}
/// A 1D array (slices) or 3D (depth slices) unordered view.
#[repr(C)]
struct MipSlicesUav {
    _mip: u32,
    _first_slice: u32,
    slices: u32,
}
#[repr(C)]
struct Tex2dUav {
    _mip: u32,
    plane: u32,
}
#[repr(C)]
struct Tex2dArrayUav {
    _mip: u32,
    _first_slice: u32,
    _slices: u32,
    plane: u32,
}

/// The words up to the end of `$field`. Not the struct's size: one that holds a 64-bit field is
/// padded to 8 bytes, and that padding (word 9 of a buffer view) is junk like the rest.
macro_rules! words_to_end_of {
    ($s:ty, $field:ident: $t:ty) => {
        (offset_of!($s, $field) + size_of::<$t>()) / 4
    };
}

/// The words of a D3D12 view description, before the console's own (the address of the memory, then
/// [`CONSOLE`]).
const DESCRIPTION: usize = size_of::<SrvDesc>() / 4;
/// The last four words of a console view description. What they mean is not known (not in any header
/// we have). Nothing here or in vkback reads them, and views alike in all else differ in them (11,000
/// shapes of the same 30 minutes). The day one is read, it has to be kept here first.
const CONSOLE: std::ops::Range<usize> = 12..16;

/// The words of a shader view between its component mapping and its union (which holds 64-bit fields).
const SRV_PADDING: std::ops::Range<usize> =
    words_to_end_of!(SrvDesc, mapping: u32)..offset_of!(SrvDesc, union) / 4;

/// How many words from its start a view of `dimension` uses of its union; `None` for a value that is
/// no dimension: what such a view means is not known, so none of its union is junk.
const fn used_words(unordered: bool, dimension: u32) -> Option<usize> {
    Some(match (unordered, dimension) {
        (false, 1) => words_to_end_of!(BufferSrv, flags: u32),
        (false, 2 | 8 | 9) => words_to_end_of!(MipsSrv, min_lod: f32),
        (false, 3 | 10) => words_to_end_of!(MipsArraySrv, min_lod: f32),
        (false, 4) => words_to_end_of!(Tex2dSrv, min_lod: f32),
        (false, 5) => words_to_end_of!(Tex2dArraySrv, min_lod: f32),
        (false, 11) => words_to_end_of!(StructureSrv, location: u64),
        (true, 1) => words_to_end_of!(BufferUav, flags: u32),
        (true, 2) => words_to_end_of!(MipUav, mip: u32),
        (true, 3 | 8) => words_to_end_of!(MipSlicesUav, slices: u32),
        (true, 4) => words_to_end_of!(Tex2dUav, plane: u32),
        (true, 5) => words_to_end_of!(Tex2dArrayUav, plane: u32),
        // Multisampled: one field, `UnusedField_NothingToDefine`.
        (_, 6) => 0,
        (_, 7) => words_to_end_of!(SlicesView, slices: u32),
        _ => return None,
    })
}

/// `desc`, the 16 words of a placed view's description, with zeros where no field is: the padding
/// before a shader view's union, the union past what the view's dimension uses, and [`CONSOLE`].
/// `resource` is the dimension of the resource it describes. A view of a buffer that says it is of
/// anything else keeps its whole union: `range::buffer_range` and vkback's slot write take such a
/// view for a buffer's, by its resource, and read that view's fields.
pub(crate) fn view_words(unordered: bool, resource: u32, desc: &[u32; 16]) -> [u32; 16] {
    const BUFFER: u32 = 1;
    let mut words = *desc;
    let union = if unordered {
        offset_of!(UavDesc, union)
    } else {
        offset_of!(SrvDesc, union)
    } / 4;
    if !unordered {
        words[SRV_PADDING].fill(0);
    }
    let fits = resource != BUFFER || desc[1] == BUFFER;
    if let Some(used) = used_words(unordered, desc[1]).filter(|_| fits) {
        words[union + used..DESCRIPTION].fill(0);
    }
    words[CONSOLE].fill(0);
    words
}

// The mirrors against the real structs.
#[cfg(windows)]
const _: () = {
    use windows::Win32::Graphics::Direct3D12::*;
    assert!(size_of::<SrvDesc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());
    assert!(size_of::<UavDesc>() == size_of::<D3D12_UNORDERED_ACCESS_VIEW_DESC>());
    assert!(size_of::<SrvDesc>() == size_of::<UavDesc>());
    assert!(
        offset_of!(SrvDesc, mapping)
            == offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Shader4ComponentMapping)
    );
    assert!(offset_of!(SrvDesc, union) == offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Anonymous));
    assert!(offset_of!(UavDesc, union) == offset_of!(D3D12_UNORDERED_ACCESS_VIEW_DESC, Anonymous));
    macro_rules! same_end {
        ($unordered:literal, $dimension:ident, $s:ty, $field:ident: $t:ty) => {
            assert!(matches!(used_words($unordered, $dimension.0 as u32), Some(w) if w == words_to_end_of!($s, $field: $t)));
        };
    }
    same_end!(false, D3D12_SRV_DIMENSION_BUFFER, D3D12_BUFFER_SRV, Flags: D3D12_BUFFER_SRV_FLAGS);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE1D, D3D12_TEX1D_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE1DARRAY, D3D12_TEX1D_ARRAY_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE2DARRAY, D3D12_TEX2D_ARRAY_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY, D3D12_TEX2DMS_ARRAY_SRV, ArraySize: u32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURE3D, D3D12_TEX3D_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_TEXCUBE_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY, D3D12_TEXCUBE_ARRAY_SRV, ResourceMinLODClamp: f32);
    same_end!(false, D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV, Location: u64);
    same_end!(true, D3D12_UAV_DIMENSION_BUFFER, D3D12_BUFFER_UAV, Flags: D3D12_BUFFER_UAV_FLAGS);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE1D, D3D12_TEX1D_UAV, MipSlice: u32);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE1DARRAY, D3D12_TEX1D_ARRAY_UAV, ArraySize: u32);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_TEX2D_UAV, PlaneSlice: u32);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE2DARRAY, D3D12_TEX2D_ARRAY_UAV, PlaneSlice: u32);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE2DMSARRAY, D3D12_TEX2DMS_ARRAY_UAV, ArraySize: u32);
    same_end!(true, D3D12_UAV_DIMENSION_TEXTURE3D, D3D12_TEX3D_UAV, WSize: u32);
};
