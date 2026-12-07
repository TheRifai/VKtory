//! Buffer descriptors composed without a driver call, and the 32-byte native slot built from them:
//! the slot composer of native descriptor heap phase 2 (VKtory-capture research
//! native-descriptor-heap-20261205.md "Phase 2"; Fable fast-track ruling 2026-12-07, port P5).
//!
//! Origin: `FastBufDesc` in clankerVI (Some1sm/clankerVI, commit 4c20b51,
//! greenfield/vkback/src/descjob.rs:262-305), GPL-3.0-or-later (its workspace Cargo.toml and
//! LICENSE). clankerVI is a fork of this vkback. Ported from it: the method. At start, ask
//! `vkGetDescriptorEXT` for a few (address, range) pairs, learn the bits of word 1 above the address
//! and the whole of word 3, refuse unless every pair agrees, then write
//! `[addr_lo, addr_hi16 | w1_hi, range, w3]` with no driver call.
//!
//! Adapted here (ours):
//! - **Range rounding.** RADV writes a raw descriptor's record count rounded up to 4 bytes
//!   (`radv_write_buffer_descriptor` -> `ac_build_raw_buffer_descriptor`; our phase-0 probe composes
//!   it the same way, vk-heapprobe `slot::raw`, 822/822 bit-equal on RADV GFX1201, Mesa 26.3.1,
//!   2026-12-05). clankerVI's two probe ranges (0x1000, 0x123450) are both multiples of 4, so its
//!   probe passes and it then writes a different record count for every range that is not (the last
//!   partial dword would read 0 instead of data). Here the probe needs a range off 4 bytes and learns
//!   the rule ([`Count`]); a driver that does anything else is refused.
//! - **Real addresses.** The probe takes its cases from the caller: at start-up, two live buffers
//!   (`VulkanBackend::fastbuf_init`), so a validation-layer run sees only real addresses and ranges
//!   inside them. The unit tests also run clankerVI's own two pairs.
//! - **Texel descriptors** (the typed half of a slot), learned per kind and format the same way
//!   (record count = range / bytes per texel, stride in word 1); ranges that are not a whole number
//!   of texels are not composed.
//! - **Null halves** come from the driver at start (RADV: 16 zero bytes), never assumed.
//! - **The slot** (`slot`): vkd3d-proton's RDNA3/4 packing, the layout phase 0 tested (cells 1-4):
//!   bytes 0-15 the typed (texel) half, bytes 16-31 the raw (SSBO) or UBO half.
//! - **Refusals carry a reason** for the start-up line, and `compose` returns `None` for what it
//!   cannot make bit-exact (address 0, range 0, a count past 32 bits, a texel range that is not
//!   whole texels, a format not learned): the caller then asks the driver, as today.
//!
//! Wrong bytes here fault the GPU or read wrong data, so nothing uses a formula the start-up probe
//! did not confirm against the driver on this device, and the switch is off by default.
//!
//! TODO(native heap phase 2): nothing writes these bytes yet. Phase 2 writes host slots from
//! victory-gpu's `Create*View` into the re-homed view heap (`heap-rehome`, `VICTORY_HEAP_REHOME`)
//! through [`composer`]; it lands after phase 1a/1b pass their gates and phase 2's point 1.

use ash::vk;
use std::sync::OnceLock;

/// Bytes of one buffer descriptor (a slot half).
pub const HALF: usize = 16;
/// Bytes of one native slot (the title's stride).
pub const SLOT: usize = 32;
/// Where the raw/UBO half starts in a slot (vkd3d-proton's `packed_raw_buffer_offset` on RDNA3+).
pub const RAW_AT: usize = 16;

/// How a descriptor's record count (word 2) follows from the range in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// The range as given.
    Bytes,
    /// The range rounded up to 4 bytes (RADV's raw descriptors).
    BytesUp4,
    /// The range in texels of this many bytes (texel descriptors; whole texels only).
    Texels(u32),
}

impl Count {
    fn of(self, range: u64) -> Option<u64> {
        match self {
            Count::Bytes => Some(range),
            Count::BytesUp4 => Some(range.next_multiple_of(4)),
            Count::Texels(b) => range.is_multiple_of(u64::from(b)).then(|| range / u64::from(b)),
        }
    }
}

/// One descriptor kind's learned formula (clankerVI's `FastBufDesc`, plus the count rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Formula {
    /// Word 1 above the 16 address bits (stride and swizzle on RDNA).
    w1_hi: u32,
    w3: u32,
    count: Count,
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

impl Formula {
    /// The descriptor for `addr`, `range` bytes, or `None` where the driver must be asked.
    #[inline]
    pub fn compose(self, addr: u64, range: u64) -> Option<[u8; HALF]> {
        if addr == 0 || range == 0 {
            return None;
        }
        let n = u32::try_from(self.count.of(range)?).ok()?;
        let mut out = [0u8; HALF];
        out[0..4].copy_from_slice(&(addr as u32).to_le_bytes());
        out[4..8].copy_from_slice(&(((addr >> 32) as u32 & 0xffff) | self.w1_hi).to_le_bytes());
        out[8..12].copy_from_slice(&n.to_le_bytes());
        out[12..16].copy_from_slice(&self.w3.to_le_bytes());
        Some(out)
    }

    /// Learns the formula of one descriptor kind from the driver (`make`: the bytes
    /// `vkGetDescriptorEXT` gives for an address and range) over `cases`, trying each count rule in
    /// `rules`. Exactly one rule must fit every case; then every case is composed and compared with
    /// the driver's bytes once more, in full.
    fn learn(size: u64, cases: &[(u64, u64)], rules: &[Count], mut make: impl FnMut(u64, u64) -> Vec<u8>) -> Result<Self, String> {
        if size != HALF as u64 {
            return Err(format!("descriptor size {size}, not {HALF}"));
        }
        if cases.len() < 2 || cases.iter().any(|&(a, r)| a == 0 || r == 0) {
            return Err("fewer than two cases, or a case with address or range 0".into());
        }
        let got: Vec<Vec<u8>> = cases.iter().map(|&(a, r)| make(a, r)).collect();
        if let Some((i, b)) = got.iter().enumerate().find(|(_, b)| b.len() != HALF) {
            return Err(format!("driver gave {} bytes for case {i}", b.len()));
        }
        let mut fits = vec![];
        for &count in rules {
            let mut learned: Option<(u32, u32)> = None;
            let ok = cases.iter().zip(&got).all(|(&(a, r), b)| {
                let (w0, w1, w2, w3) = (word(b, 0), word(b, 1), word(b, 2), word(b, 3));
                let fields = w0 == a as u32 && (w1 & 0xffff) == ((a >> 32) as u32 & 0xffff) && count.of(r).is_some_and(|n| u64::from(w2) == n);
                let hi = (w1 & !0xffff, w3);
                fields && *learned.get_or_insert(hi) == hi
            });
            if ok {
                let (w1_hi, w3) = learned.unwrap();
                fits.push(Formula { w1_hi, w3, count });
            }
        }
        let f = match fits.as_slice() {
            [f] => *f,
            [] => return Err(format!("no formula fits the driver's bytes (first case: {})", hex(&got[0]))),
            _ => return Err("the cases do not tell the count rules apart (need a range off 4 bytes)".into()),
        };
        for (&(a, r), b) in cases.iter().zip(&got) {
            if f.compose(a, r).as_ref().map(|c| &c[..]) != Some(&b[..]) {
                return Err(format!("composed bytes differ at {a:#x} +{r}: driver {}", hex(b)));
            }
        }
        Ok(f)
    }

    /// A raw (SSBO or UBO) kind. The cases must include a range that is not a multiple of 4.
    pub fn learn_raw(size: u64, cases: &[(u64, u64)], make: impl FnMut(u64, u64) -> Vec<u8>) -> Result<Self, String> {
        Self::learn(size, cases, &[Count::Bytes, Count::BytesUp4], make)
    }

    /// A texel kind of `bytes` per texel; cases whose range is not whole texels are left out. The
    /// stride field (word 1 bits 16-29) must hold `bytes`.
    pub fn learn_texel(size: u64, bytes: u32, cases: &[(u64, u64)], make: impl FnMut(u64, u64) -> Vec<u8>) -> Result<Self, String> {
        let cases: Vec<(u64, u64)> = cases.iter().copied().filter(|&(_, r)| bytes != 0 && r.is_multiple_of(u64::from(bytes))).collect();
        let f = Self::learn(size, &cases, &[Count::Texels(bytes)], make)?;
        if (f.w1_hi >> 16) & 0x3fff != bytes {
            return Err(format!("stride field {} for {bytes}-byte texels", (f.w1_hi >> 16) & 0x3fff));
        }
        Ok(f)
    }
}

fn hex(b: &[u8]) -> String {
    b.chunks(4).map(|c| c.iter().rev().map(|x| format!("{x:02x}")).collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// A texel kind: uniform (SRV) or storage (UAV) texel buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Texel {
    Uniform,
    Storage,
}

/// A raw kind: storage buffer (raw and structured SRV/UAV) or uniform buffer (CBV).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raw {
    Storage,
    Uniform,
}

/// Everything phase 2 needs to write a buffer-family slot without a driver call, learned at start.
#[derive(Clone, Debug)]
pub struct Composer {
    pub ssbo: Formula,
    pub ubo: Formula,
    /// Per texel kind and format; a format missing here is composed by the driver.
    pub texel: Vec<(Texel, vk::Format, Formula)>,
    /// The driver's null descriptors: typed (texel) and raw.
    pub null_texel: [u8; HALF],
    pub null_raw: [u8; HALF],
}

impl Composer {
    pub fn raw(&self, kind: Raw, addr: u64, range: u64) -> Option<[u8; HALF]> {
        match kind {
            Raw::Storage => self.ssbo,
            Raw::Uniform => self.ubo,
        }
        .compose(addr, range)
    }

    pub fn texel(&self, kind: Texel, format: vk::Format, addr: u64, range: u64) -> Option<[u8; HALF]> {
        self.texel.iter().find(|t| t.0 == kind && t.1 == format)?.2.compose(addr, range)
    }

    /// A buffer SRV/UAV slot: `[typed view of `format` (or null) @0 | raw view @16]`, or `None`
    /// where either half needs the driver.
    pub fn buffer_slot(&self, addr: u64, range: u64, typed: Option<(Texel, vk::Format)>, raw: Raw) -> Option<[u8; SLOT]> {
        let t = match typed {
            Some((k, f)) => self.texel(k, f, addr, range)?,
            None => self.null_texel,
        };
        Some(slot(t, self.raw(raw, addr, range)?))
    }

    /// A CBV slot: `[null @0 | UBO @16]`.
    pub fn cbv_slot(&self, addr: u64, range: u64) -> Option<[u8; SLOT]> {
        Some(slot(self.null_texel, self.ubo.compose(addr, range)?))
    }

    /// A null slot (both halves the driver's null).
    pub fn null_slot(&self) -> [u8; SLOT] {
        slot(self.null_texel, self.null_raw)
    }

    /// One start-up line.
    pub fn describe(&self) -> String {
        format!(
            "ssbo w1_hi {:#x} w3 {:#010x} {:?}, ubo w1_hi {:#x} w3 {:#010x} {:?}, {} texel kind/formats",
            self.ssbo.w1_hi, self.ssbo.w3, self.ssbo.count, self.ubo.w1_hi, self.ubo.w3, self.ubo.count, self.texel.len()
        )
    }
}

/// A 32-byte slot from its typed and raw halves.
pub fn slot(typed: [u8; HALF], raw: [u8; HALF]) -> [u8; SLOT] {
    let mut s = [0u8; SLOT];
    s[..HALF].copy_from_slice(&typed);
    s[RAW_AT..].copy_from_slice(&raw);
    s
}

/// The (address, range) cases the start-up probe asks for in each of `bufs` (address, size): ranges
/// 4 KiB, 6 and 5 bytes (off 4 bytes: the count rule), 100 bytes and 64 KiB; texel ranges 48, 4800
/// and 65520 (multiples of 48: whole texels for 1-16-byte formats and the 12-byte one). Offsets are
/// multiples of 256 (every alignment the driver asks for); cases past a buffer's end are left out.
pub fn probe_cases(bufs: &[(u64, u64)]) -> Vec<(u64, u64)> {
    const CASES: [(u64, u64); 8] = [(0, 4096), (256, 6), (768, 5), (4352, 100), (1 << 16, 65536), (0, 48), (512, 4800), (8192, 65520)];
    bufs.iter().flat_map(|&(base, size)| CASES.iter().filter(move |&&(o, r)| o + r <= size).map(move |&(o, r)| (base + o, r))).collect()
}

/// Texel formats learned at start with their bytes per texel (vk-heapprobe cell 4's list).
pub const TEXEL_FORMATS: [(vk::Format, u32); 13] = [
    (vk::Format::R32_UINT, 4),
    (vk::Format::R32_SINT, 4),
    (vk::Format::R32_SFLOAT, 4),
    (vk::Format::R32G32B32A32_UINT, 16),
    (vk::Format::R32G32B32A32_SFLOAT, 16),
    (vk::Format::R16G16B16A16_SFLOAT, 8),
    (vk::Format::R8G8B8A8_UNORM, 4),
    (vk::Format::R16_UINT, 2),
    (vk::Format::R8_UINT, 1),
    (vk::Format::R32G32_UINT, 8),
    (vk::Format::R16G16_SFLOAT, 4),
    (vk::Format::A2B10G10R10_UNORM_PACK32, 4),
    (vk::Format::B10G11R11_UFLOAT_PACK32, 4),
];

/// `VKB_FAST_BUFDESC` (ab, default 0). `1`: at start, learn the buffer descriptor formulas from the
/// driver ([`Composer`]) and log `vkback: fast buffer descriptors ready: ...` or `... refused (driver
/// path kept): <reason>`; nothing writes composed bytes yet (phase 2 will, through [`composer`]).
/// `0` or unset: no probe. Any other value stops the start. Owner: native heap phase 2. Reason: wrong
/// descriptor bytes fault the GPU; the composer stays off until phase 2's gate. Removal: when phase 2
/// is adopted, the switch goes and the probe stays as the start-up check (refusal = driver path).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse(crate::envc!("VKB_FAST_BUFDESC").ok()).unwrap_or_else(|e| panic!("{e}")))
}

/// The switch's value: unset and `0` are off, `1` on, anything else an error.
pub(crate) fn parse(v: Option<&str>) -> Result<bool, String> {
    match v {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(v) => Err(format!("VKB_FAST_BUFDESC={v:?}: must be 0 or 1")),
    }
}

static COMPOSER: OnceLock<Composer> = OnceLock::new();

/// The composer, when the switch is on and the start-up probe passed on this device.
pub fn composer() -> Option<&'static Composer> {
    COMPOSER.get()
}

/// The driver's bytes for one buffer descriptor (`size` bytes; address 0 = the null descriptor,
/// which takes VK_WHOLE_SIZE as `descjob::buf_blob` does).
fn driver(dbx: &ash::ext::descriptor_buffer::Device, ty: vk::DescriptorType, format: vk::Format, size: u64, addr: u64, range: u64) -> Vec<u8> {
    let range = if addr == 0 { vk::WHOLE_SIZE } else { range };
    let ai = vk::DescriptorAddressInfoEXT::default().address(addr).range(range).format(format);
    let data = match ty {
        vk::DescriptorType::UNIFORM_TEXEL_BUFFER => vk::DescriptorDataEXT { p_uniform_texel_buffer: &ai },
        vk::DescriptorType::STORAGE_TEXEL_BUFFER => vk::DescriptorDataEXT { p_storage_texel_buffer: &ai },
        vk::DescriptorType::STORAGE_BUFFER => vk::DescriptorDataEXT { p_storage_buffer: &ai },
        _ => vk::DescriptorDataEXT { p_uniform_buffer: &ai },
    };
    let mut out = vec![0u8; size as usize];
    // SAFETY: `ai` outlives the call; `out` is the descriptor size the device reports for `ty`.
    unsafe { dbx.get_descriptor(&vk::DescriptorGetInfoEXT::default().ty(ty).data(data), &mut out) };
    out
}

impl crate::VulkanBackend {
    /// At start (`Live::new`): with `VKB_FAST_BUFDESC=1`, learn the formulas and keep the composer
    /// for phase 2, or log why not. Off: nothing.
    pub(crate) fn fastbuf_init(&self) {
        if !on() {
            return;
        }
        match self.fastbuf_probe() {
            Ok(c) => {
                eprintln!("vkback: fast buffer descriptors ready: {}", c.describe());
                let _ = COMPOSER.set(c);
            }
            Err(e) => eprintln!("vkback: fast buffer descriptors refused (driver path kept): {e}"),
        }
    }

    fn fastbuf_probe(&self) -> Result<Composer, String> {
        type U = vk::BufferUsageFlags;
        let usage = U::STORAGE_BUFFER | U::UNIFORM_BUFFER | U::UNIFORM_TEXEL_BUFFER | U::STORAGE_TEXEL_BUFFER;
        // Two live buffers in different memory (device-local, host-visible), so the cases' high
        // address bits can differ; freed before return.
        let a = self.d.buffer(1 << 20, usage, false)?;
        let b = match self.d.buffer(1 << 20, usage, true) {
            Ok(b) => b,
            Err(e) => {
                self.d.free_buf(a);
                return Err(e);
            }
        };
        let r = self.fastbuf_learn(&probe_cases(&[(a.addr, a.size), (b.addr, b.size)]));
        self.d.free_buf(a);
        self.d.free_buf(b);
        r
    }

    fn fastbuf_learn(&self, cases: &[(u64, u64)]) -> Result<Composer, String> {
        let mut props = vk::PhysicalDeviceDescriptorBufferPropertiesEXT::default();
        let mut p2 = vk::PhysicalDeviceProperties2::default().push_next(&mut props);
        // SAFETY: a query on the live physical device.
        unsafe { self.d.instance.get_physical_device_properties2(self.d.phys, &mut p2) };
        let (ssz, usz) = (props.storage_buffer_descriptor_size as u64, props.uniform_buffer_descriptor_size as u64);
        let (utsz, stsz) = (props.uniform_texel_buffer_descriptor_size as u64, props.storage_texel_buffer_descriptor_size as u64);
        let dbx = &self.dbx;
        type T = vk::DescriptorType;
        let none = vk::Format::UNDEFINED;
        let ssbo = Formula::learn_raw(ssz, cases, |a, r| driver(dbx, T::STORAGE_BUFFER, none, ssz, a, r)).map_err(|e| format!("ssbo: {e}"))?;
        let ubo_max = u64::from(self.d.limits.max_uniform_buffer_range);
        let ubo_cases: Vec<(u64, u64)> = cases.iter().copied().filter(|c| c.1 <= ubo_max).collect();
        let ubo = Formula::learn_raw(usz, &ubo_cases, |a, r| driver(dbx, T::UNIFORM_BUFFER, none, usz, a, r)).map_err(|e| format!("ubo: {e}"))?;
        let null_raw = driver(dbx, T::STORAGE_BUFFER, none, ssz, 0, 0);
        if driver(dbx, T::UNIFORM_BUFFER, none, usz, 0, 0) != null_raw {
            return Err("the SSBO and UBO null descriptors differ".into());
        }
        let null_texel = driver(dbx, T::UNIFORM_TEXEL_BUFFER, vk::Format::R32_UINT, utsz, 0, 0);
        if utsz != HALF as u64 || stsz != HALF as u64 || null_raw.len() != HALF || driver(dbx, T::STORAGE_TEXEL_BUFFER, vk::Format::R32_UINT, stsz, 0, 0) != null_texel {
            return Err(format!("texel descriptor sizes {utsz}/{stsz} or null descriptors not {HALF} bytes alike"));
        }
        let max_texels = u64::from(self.d.limits.max_texel_buffer_elements);
        let mut texel = vec![];
        for (fmt, bytes) in TEXEL_FORMATS {
            // SAFETY: a query on the live physical device.
            let feats = unsafe { self.d.instance.get_physical_device_format_properties(self.d.phys, fmt) }.buffer_features;
            let tc: Vec<(u64, u64)> = cases.iter().copied().filter(|c| c.1 / u64::from(bytes) <= max_texels).collect();
            for (kind, ty, need, sz) in [
                (Texel::Uniform, T::UNIFORM_TEXEL_BUFFER, vk::FormatFeatureFlags::UNIFORM_TEXEL_BUFFER, utsz),
                (Texel::Storage, T::STORAGE_TEXEL_BUFFER, vk::FormatFeatureFlags::STORAGE_TEXEL_BUFFER, stsz),
            ] {
                if !feats.contains(need) {
                    continue;
                }
                let f = Formula::learn_texel(sz, bytes, &tc, |a, r| driver(dbx, ty, fmt, sz, a, r)).map_err(|e| format!("{kind:?} texel {fmt:?}: {e}"))?;
                texel.push((kind, fmt, f));
            }
        }
        Ok(Composer { ssbo, ubo, texel, null_texel: null_texel.try_into().unwrap(), null_raw: null_raw.try_into().unwrap() })
    }
}

#[cfg(test)]
mod tests;
