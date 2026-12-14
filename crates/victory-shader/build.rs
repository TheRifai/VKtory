//! Fingerprint of the translator's own source, for the shader cache key
//! (`victory-gpu`'s `shader_cache`, vkback's `shader::cache_folder` through
//! translate-dir): its token form (`build/srchash.rs`) and its Cargo.toml, so a
//! rebuild after a comment or test change keeps every cached translation. Also lists every
//! `VICTORY_*` switch the translator reads (string literals in that form),
//! whose values join the key at run time. Reads only this crate's `src`
//! folder and Cargo.toml; writes nothing but cargo directives.

use std::path::Path;

#[path = "build/srchash.rs"]
mod srchash;

fn main() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let tree = srchash::tree(&src, |p| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())));
    let manifest = std::fs::read_to_string(src.with_file_name("Cargo.toml")).unwrap_or_else(|e| panic!("Cargo.toml: {e}"));
    let mut switches = std::collections::BTreeSet::new();
    for (_, tokens) in &tree {
        for t in tokens {
            let Some(name) = t.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
                continue;
            };
            if name.len() > "VICTORY_".len()
                && name.starts_with("VICTORY_")
                && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                switches.insert(name.to_string());
            }
        }
    }
    println!("cargo:rustc-env=VICTORY_SHADER_SOURCE_HASH={}", srchash::crate_hash(&tree, &manifest));
    let joined: Vec<_> = switches.into_iter().collect();
    println!("cargo:rustc-env=VICTORY_SHADER_SWITCHES={}", joined.join(","));
}
