//! translate-dir's own part of the translator's cache key (`--fingerprint`'s second word): the
//! token form of its source (victory-shader's `build/srchash.rs`: comments and tests do not
//! count), its Cargo.toml (features) and its Cargo.lock (the resolved version of every crate the
//! translator links). With victory-shader's own source hash in the first word, a rebuild that
//! changes none of these keeps the cache; vkback no longer keys on translate-dir's bytes.

use std::path::Path;

#[path = "../../../crates/victory-shader/build/srchash.rs"]
mod srchash;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for f in ["src/main.rs", "Cargo.toml", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={f}");
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
    let mut h = srchash::Fnv::start();
    h.part("main.rs", srchash::strip(&read("src/main.rs")).0.iter().map(String::as_str));
    for f in ["Cargo.toml", "Cargo.lock"] {
        h.part(f, [read(f).as_str()]);
    }
    println!("cargo:rustc-env=TRANSLATE_DIR_SOURCE_HASH={}", h.hex());
}
