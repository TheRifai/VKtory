//! What title memory a buffer view names: its address and length, decoded from the view's
//! description words through the windows crate's D3D12 layouts (rule 7). Read by the slot-read
//! dedupe (`descriptor::slot_dedupable`) and the draw state (`draw.rs`).

use windows::Win32::Graphics::Direct3D12::*;

use super::View;

/// A view description from its words, with the format as the host has it.
fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

/// A buffer view of title memory at `address` on its host copy: the first
/// element moves by the copy's offset.
/// Bytes per element of a buffer view.
fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// The title memory a buffer shader or unordered access view reads: its
/// address and length.
pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}


/// [`buffer_range`] of an unordered access view of memory at `base`.
fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    Some((
        base + buffer.FirstElement * element,
        u64::from(buffer.NumElements) * element,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::placed_view;

    /// A placed buffer view names the same memory with the junk of its description and without.
    #[test]
    fn a_cleaned_view_names_the_same_memory() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u32
        };
        let mut named = 0;
        for n in 0..20_000u32 {
            let mut resource: [u32; 14] = std::array::from_fn(|_| next());
            let mut desc: [u32; 16] = std::array::from_fn(|_| next());
            // Every view dimension: a view of a buffer is read as a buffer view, whatever it says it is.
            (resource[0], desc[1], desc[11]) = (1, n % 13, 0xd);
            desc[0] %= 133;
            for unordered in [false, true] {
                // The 64-bit first element stays small: its product with the stride is no overflow test.
                let union = if unordered { 2 } else { 4 };
                (desc[union], desc[union + 1]) = (desc[union] >> 8, 0);
                desc[union + 3] = if n % 2 == 0 { 0 } else { desc[union + 3] >> 20 };
                let raw = placed_view(unordered, resource, desc, false);
                let cleaned = placed_view(unordered, resource, desc, true);
                assert_ne!(raw, cleaned);
                let range = buffer_range(&raw);
                named += u32::from(range.is_some());
                assert_eq!(range, buffer_range(&cleaned), "unordered {unordered}: {desc:x?}");
            }
        }
        assert!(named > 20_000, "{named}");
    }
}
