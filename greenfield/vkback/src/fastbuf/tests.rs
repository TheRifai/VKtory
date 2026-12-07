//! The composer against the driver's bytes as captured on the owner's card: vk-heapprobe run
//! 20261205-194729 (native-heap-phase0 6da5687; AMD Radeon RX 9070 XT, RADV GFX1201, Mesa
//! 26.3.1-arch3.5). That run logged word 3 of every kind and format (cell 4 "word 3 ..." lines),
//! the null descriptors (all zero), and composed 822/822 descriptors bit-equal to
//! vkGetDescriptorEXT with the formula below over the addresses and ranges below. `radv` here is
//! that formula with those word 3 values: the driver as it behaved in that run.
use super::*;

/// Cell 4's buffers: the data buffer (4 MiB) and the 32-bit buffer (1 MiB), at their run addresses.
const BUFS: [(u64, u64); 2] = [(0xffff_8001_0020_0000, 4 << 20), (0xffff_8000_000c_0000, 1 << 20)];
const OFFSETS: [u64; 5] = [0, 256, 4352, (1 << 20) + 768, 3 << 20];
const RAW_RANGES: [u64; 5] = [4, 6, 100, 65536, (1 << 20) - 1];
const TEXEL_RANGES: [u64; 4] = [48, 4800, 65520, 1_048_560];
/// Word 3 of SSBO and UBO descriptors in that run.
const RAW_W3: u32 = 0x3001_6fac;
/// Word 3 per texel format in that run (uniform and storage alike).
const TEXEL_W3: [(vk::Format, u32, u32); 12] = [
    (vk::Format::R32_UINT, 4, 0x1001_4204),
    (vk::Format::R32_SFLOAT, 4, 0x1001_6204),
    (vk::Format::R32G32B32A32_UINT, 16, 0x1003_dfac),
    (vk::Format::R16G16B16A16_SFLOAT, 8, 0x1003_9fac),
    (vk::Format::R8G8B8A8_UNORM, 4, 0x1002_afac),
    (vk::Format::R16_UINT, 2, 0x1000_b204),
    (vk::Format::R8_UINT, 1, 0x1000_5204),
    (vk::Format::R32G32_UINT, 8, 0x1003_022c),
    (vk::Format::R16G16_SFLOAT, 4, 0x1001_d22c),
    (vk::Format::A2B10G10R10_UNORM_PACK32, 4, 0x1002_4fac),
    (vk::Format::B10G11R11_UFLOAT_PACK32, 4, 0x1001_e3ac),
    (vk::Format::R32G32B32_SFLOAT, 12, 0x1003_c3ac),
];

fn bytes(w: [u32; 4]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// RADV's raw descriptor in that run: zero for address 0, else the range rounded up to 4.
fn radv_raw(a: u64, r: u64) -> Vec<u8> {
    if a == 0 {
        return vec![0; 16];
    }
    bytes([a as u32, (a >> 32) as u32 & 0xffff, r.next_multiple_of(4) as u32, RAW_W3])
}

/// RADV's texel descriptor in that run: stride in word 1, the count in texels.
fn radv_texel(w3: u32, b: u32) -> impl Fn(u64, u64) -> Vec<u8> {
    move |a, r| if a == 0 { vec![0; 16] } else { bytes([a as u32, ((a >> 32) as u32 & 0xffff) | (b << 16), (r / u64::from(b)) as u32, w3]) }
}

/// Cell 4's grid for `ranges`.
fn grid(ranges: &[u64]) -> Vec<(u64, u64)> {
    let mut v = vec![];
    for (base, size) in BUFS {
        for off in OFFSETS {
            for &r in ranges {
                if off + r <= size {
                    v.push((base + off, r));
                }
            }
        }
    }
    v
}

fn start_cases() -> Vec<(u64, u64)> {
    probe_cases(&BUFS)
}

#[test]
fn raw_formula_is_learned_and_bit_exact_over_cell_4() {
    let f = Formula::learn_raw(16, &start_cases(), radv_raw).expect("RADV's layout");
    assert_eq!(f, Formula { w1_hi: 0, w3: RAW_W3, count: Count::BytesUp4 });
    // Cell 4's raw cases: 38 per kind (+ the null case there), as its 822 = 2 x 39 + 24 x 31.
    let g = grid(&RAW_RANGES);
    assert_eq!((g.len(), grid(&TEXEL_RANGES).len()), (38, 30));
    for (a, r) in g {
        assert_eq!(f.compose(a, r).unwrap().to_vec(), radv_raw(a, r), "{a:#x} +{r}");
    }
    // A literal case (vk-heapprobe slot.rs `compose_round_trips`): 6 bytes are 8 records.
    assert_eq!(f.compose(0x1234_5678_9abc, 6).unwrap().to_vec(), bytes([0x5678_9abc, 0x1234, 8, RAW_W3]));
}

#[test]
fn clankervi_pairs_pass_but_cannot_learn_the_rounding() {
    // clankerVI's own two pairs (both ranges multiples of 4): its formula fits them, and so does the
    // rounding one, so they cannot tell the two apart. Its exact-range formula then differs from
    // the driver at any odd range; ours refuses to choose and asks for a range off 4 bytes.
    let pairs = [(0x0000_1234_5678_9ab0u64, 0x1000u64), (0x0000_0000_2000_0040, 0x0012_3450)];
    let e = Formula::learn_raw(16, &pairs, radv_raw).unwrap_err();
    assert!(e.contains("tell the count rules apart"), "{e}");
    let theirs = Formula { w1_hi: 0, w3: RAW_W3, count: Count::Bytes };
    assert_ne!(theirs.compose(0x1000, 6).unwrap().to_vec(), radv_raw(0x1000, 6));
    // With one odd range added, the rule is learned.
    let mut more = pairs.to_vec();
    more.push((0x0000_0000_2000_0100, 6));
    assert_eq!(Formula::learn_raw(16, &more, radv_raw).unwrap().count, Count::BytesUp4);
}

#[test]
fn a_driver_that_keeps_the_range_is_learned_as_exact() {
    let exact = |a: u64, r: u64| bytes([a as u32, (a >> 32) as u32 & 0xffff, r as u32, RAW_W3]);
    let f = Formula::learn_raw(16, &start_cases(), exact).unwrap();
    assert_eq!(f.count, Count::Bytes);
    assert_eq!(f.compose(0x2000, 6).unwrap().to_vec(), exact(0x2000, 6));
}

#[test]
fn word_1_high_bits_are_kept() {
    // A driver that sets bits above the address in word 1 (clankerVI's `w1_hi`).
    let d = |a: u64, r: u64| bytes([a as u32, ((a >> 32) as u32 & 0xffff) | 0x8000_0000, r.next_multiple_of(4) as u32, 7]);
    let f = Formula::learn_raw(16, &start_cases(), d).unwrap();
    assert_eq!((f.w1_hi, f.w3), (0x8000_0000, 7));
    assert_eq!(f.compose(0xffff_8000_0000_0100, 100).unwrap().to_vec(), d(0xffff_8000_0000_0100, 100));
}

#[test]
fn refusals() {
    let cases = start_cases();
    assert!(Formula::learn_raw(32, &cases, radv_raw).unwrap_err().contains("size 32"));
    assert!(Formula::learn_raw(16, &cases, |_, _| vec![0; 8]).unwrap_err().contains("8 bytes"));
    assert!(Formula::learn_raw(16, &cases[..1], radv_raw).is_err());
    assert!(Formula::learn_raw(16, &[(0, 4), (0x1000, 6)], radv_raw).is_err());
    // Rounding to 16, word 3 that follows the address, and a moved address field: no formula.
    let to16 = |a: u64, r: u64| bytes([a as u32, (a >> 32) as u32 & 0xffff, r.next_multiple_of(16) as u32, RAW_W3]);
    assert!(Formula::learn_raw(16, &cases, to16).unwrap_err().contains("no formula"));
    let w3_moves = |a: u64, r: u64| bytes([a as u32, (a >> 32) as u32 & 0xffff, r.next_multiple_of(4) as u32, (a >> 8) as u32]);
    assert!(Formula::learn_raw(16, &cases, w3_moves).is_err());
    let shifted = |a: u64, r: u64| bytes([(a >> 8) as u32, (a >> 40) as u32 & 0xffff, r.next_multiple_of(4) as u32, RAW_W3]);
    assert!(Formula::learn_raw(16, &cases, shifted).is_err());
}

#[test]
fn compose_leaves_to_the_driver_what_it_cannot_make() {
    let f = Formula { w1_hi: 0, w3: RAW_W3, count: Count::BytesUp4 };
    assert_eq!(f.compose(0, 64), None, "null: the driver's template");
    assert_eq!(f.compose(0x1000, 0), None);
    assert_eq!(f.compose(0x1000, 0xffff_fffd), None, "rounds past 32 bits");
    assert!(f.compose(0x1000, 0xffff_fffc).is_some());
    let t = Formula { w1_hi: 4 << 16, w3: 1, count: Count::Texels(4) };
    assert_eq!(t.compose(0x1000, 6), None, "not whole texels");
}

#[test]
fn texel_formulas_are_learned_and_bit_exact_over_cell_4() {
    for (fmt, b, w3) in TEXEL_W3 {
        let f = Formula::learn_texel(16, b, &start_cases(), radv_texel(w3, b)).unwrap_or_else(|e| panic!("{fmt:?}: {e}"));
        assert_eq!(f, Formula { w1_hi: b << 16, w3, count: Count::Texels(b) }, "{fmt:?}");
        for (a, r) in grid(&TEXEL_RANGES) {
            assert_eq!(f.compose(a, r).unwrap().to_vec(), radv_texel(w3, b)(a, r), "{fmt:?} {a:#x} +{r}");
        }
    }
    // A stride field that does not hold the texel size: refused.
    let wrong = |a: u64, r: u64| bytes([a as u32, (a >> 32) as u32 & 0xffff, (r / 4) as u32, 9]);
    assert!(Formula::learn_texel(16, 4, &start_cases(), wrong).unwrap_err().contains("stride"));
}

fn test_composer() -> Composer {
    let cases = start_cases();
    let mut texel = vec![];
    for (fmt, b, w3) in TEXEL_W3 {
        for k in [Texel::Uniform, Texel::Storage] {
            texel.push((k, fmt, Formula::learn_texel(16, b, &cases, radv_texel(w3, b)).unwrap()));
        }
    }
    Composer {
        ssbo: Formula::learn_raw(16, &cases, radv_raw).unwrap(),
        ubo: Formula::learn_raw(16, &cases, radv_raw).unwrap(),
        texel,
        null_texel: [0; 16],
        null_raw: [0; 16],
    }
}

#[test]
fn slots_follow_the_phase_0_layout() {
    let c = test_composer();
    let (a, r) = (0xffff_8001_0020_0100, 4800);
    // Buffer SRV, typed R32_UINT: [texel @0 | SSBO @16] (vk-heapprobe slot.rs `pack`).
    let s = c.buffer_slot(a, r, Some((Texel::Uniform, vk::Format::R32_UINT)), Raw::Storage).unwrap();
    assert_eq!(s[..16].to_vec(), radv_texel(0x1001_4204, 4)(a, r));
    assert_eq!(s[16..].to_vec(), radv_raw(a, r));
    // Raw view: null typed half.
    let s = c.buffer_slot(a, 6, None, Raw::Storage).unwrap();
    assert_eq!((s[..16].to_vec(), s[16..].to_vec()), (vec![0; 16], radv_raw(a, 6)));
    // CBV: [null | UBO].
    let s = c.cbv_slot(a, 256).unwrap();
    assert_eq!((s[..16].to_vec(), s[16..].to_vec()), (vec![0; 16], radv_raw(a, 256)));
    assert_eq!(c.null_slot(), [0; 32]);
    // A format not learned, or a typed range that is not whole texels: the driver's turn.
    assert_eq!(c.buffer_slot(a, r, Some((Texel::Uniform, vk::Format::R64_UINT)), Raw::Storage), None);
    assert_eq!(c.buffer_slot(a, 4802, Some((Texel::Uniform, vk::Format::R32_UINT)), Raw::Storage), None);
    assert_eq!(c.cbv_slot(0, 256), None);
    assert!(c.describe().contains("w3 0x30016fac BytesUp4"));
}

#[test]
fn start_cases_stay_inside_their_buffers_and_include_odd_ranges() {
    let cases = probe_cases(&[(0x10_0000, 1 << 20), (0x8000_0000, 8192)]);
    assert!(cases.iter().all(|&(a, r)| (a >= 0x10_0000 && a + r <= 0x20_0000) || (a >= 0x8000_0000 && a + r <= 0x8000_2000)));
    assert!(cases.iter().any(|c| !c.1.is_multiple_of(4)));
    assert_eq!(cases.iter().filter(|c| c.0 >= 0x8000_0000).count(), 6, "the small buffer drops cases past its end");
}

#[test]
fn switch_is_strictly_0_or_1() {
    assert_eq!(parse(None), Ok(false));
    assert_eq!(parse(Some("0")), Ok(false));
    assert_eq!(parse(Some("1")), Ok(true));
    for v in ["", "2", "on", "yes", " 1"] {
        assert!(parse(Some(v)).is_err(), "{v:?}");
    }
}
