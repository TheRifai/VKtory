//! Synthetic BCPack cases: 1,076 packed inputs with the length and FNV-1a hash of the BC blocks
//! they decode to (no texture data; the data files are in `tests/bcpack_goldens/`). From Mandy PR
//! #2567 (cb947ea, GPL-3.0-or-later) by way of Darner 150de10 and Valhalla-xmem fd91917 (GPL-3.0).
//! Per their docs/bcpack.md: 950 streams from a synthetic symbol encoder and 126 round trips of
//! synthetic blocks through the console SDK's compressor; every expected length and hash is of the
//! console SDK decompressor's output. No title data. The generator named in the data files'
//! header (`tools/gen_bcpack_goldens.py`) lives in the source repository, not here. Adopted on the
//! owner's decision of 2026-12-06 (docs/asset-policy.md).
//!
//! Runs only with a tables file (`VICTORY_BCPACK_TABLES`, a path native `cargo test` can open), as
//! `the_supplied_tables_parse`: none ships with the repository. BC2 cases are skipped: our
//! decoder leaves BC2 out (no title data uses it).

use super::*;

struct Case {
    name: &'static str,
    packed: &'static str,
    size: usize,
    hash: u64,
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes().chunks_exact(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

#[test]
fn synthetic_cases_decode_to_their_hashes() {
    if std::env::var_os(TABLES_ENV).is_none() {
        return;
    }
    let tables = Tables::load().unwrap();
    let groups: [&[Case]; 7] = [
        include!("../tests/bcpack_goldens/bc1.rs"),
        include!("../tests/bcpack_goldens/bc2.rs"),
        include!("../tests/bcpack_goldens/bc3.rs"),
        include!("../tests/bcpack_goldens/bc4.rs"),
        include!("../tests/bcpack_goldens/bc5.rs"),
        include!("../tests/bcpack_goldens/bc6.rs"),
        include!("../tests/bcpack_goldens/bc7.rs"),
    ];
    let (mut run, mut skipped, mut failed) = (0, 0, Vec::new());
    for (bc, cases) in (1..=7u8).zip(groups) {
        for case in cases {
            if bc == 2 {
                skipped += 1;
                continue;
            }
            run += 1;
            let packed = hex(case.packed);
            // 16 guard bytes each side: the decoder writes inside its output only.
            let mut guarded = vec![0xa5; case.size + 32];
            let got = decode(bc, &packed, &mut guarded[16..16 + case.size], &tables);
            let guards = guarded[..16].iter().chain(&guarded[16 + case.size..]).all(|&b| b == 0xa5);
            match got {
                Err(e) => failed.push(format!("{}: error {}", case.name, e.0)),
                Ok(()) if !guards => failed.push(format!("{}: wrote outside its output", case.name)),
                Ok(()) if fnv(&guarded[16..16 + case.size]) != case.hash => failed.push(format!("{}: other bytes", case.name)),
                Ok(()) => {}
            }
        }
    }
    assert_eq!(run + skipped, 1076);
    // Known: streams whose flushed fragments leave out their last zero bytes, which our lane
    // scheduler rejects (upstream VIctory too; Darner's scheduler from Mandy #2567 takes them).
    // Whether title streams do this is open: issue #51.
    let known = |f: &String| f.ends_with(": error the stream ends early or is corrupt") && (f.starts_with("bc1-") || f.starts_with("bc4-"));
    let (k, failed): (Vec<_>, Vec<_>) = failed.into_iter().partition(known);
    assert_eq!(k.len(), 50, "the known BC1/BC4 fragment cases changed:\n{}", k.join("\n"));
    assert!(failed.is_empty(), "{} of {run} cases failed (BC2 skipped: {skipped}):\n{}", failed.len(), failed.join("\n"));
}
