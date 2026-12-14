//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;
pub mod walk;
// The token form the build script keys the translator's cache on (build.rs), here for its tests.
#[cfg(test)]
#[path = "../build/srchash.rs"]
mod srchash;

/// The translator's own tree: its test files are left out, its code files are in.
#[cfg(test)]
#[test]
fn this_crates_tree_leaves_out_its_test_files() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let names: Vec<String> = srchash::tree(&src, |p| std::fs::read_to_string(p).unwrap()).into_iter().map(|(rel, _)| rel).collect();
    assert!(names.iter().any(|n| n == "emit/mod.rs"), "{names:?}");
    assert!(names.iter().any(|n| n == "lib.rs"), "{names:?}");
    assert!(!names.iter().any(|n| n.ends_with("_tests.rs")), "{names:?}");
    // The key hashes this crate's source only: a path dependency's source would not be in it
    // (crates.io ones are, at their locked version, through translate-dir's Cargo.lock).
    let manifest = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    assert!(!manifest.contains("path ="), "victory-shader has a path dependency: add its source to the key (build.rs)");
}

/// The version of what the translator makes, part of the key of every
/// cached translation (`victory-gpu`'s `shader_cache`): **bump it with any
/// change that changes the translation of a shader** (its DXIL or what the
/// host binds for it). Changes that do not (speed, diagnostics, tests,
/// shaders that did not translate before) leave it, and every shader
/// translated before is kept across the rebuild. `victory shaders`
/// translates again what an earlier build of the translator cached and says
/// how many came out different: if any did, the bump was due.
pub const TRANSLATOR_VERSION: u32 = 18;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}
