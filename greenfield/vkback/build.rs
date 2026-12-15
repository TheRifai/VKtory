//! Compiles the compute shaders in shaders/ (*.comp) to SPIR-V in OUT_DIR, where the code includes
//! them (`include_bytes!(concat!(env!("OUT_DIR"), "/<name>.spv"))`). The .spv files are not in git
//! (.gitignore `*.spv`): before 2026-11-29 every worktree carried hand-made copies, so a changed .comp
//! did nothing in a worktree whose copy was older, without a sign (shore-jar: the clamp.comp fix; rule
//! 3, one source). glslc (shaderc) with the flags the hand-made copies were made with: their bytes are
//! identical (checked for all six, 2026-11-29).
use std::path::Path;
use std::process::Command;

#[path = "../../crates/victory-shader/build/srchash.rs"]
mod srchash;

#[path = "build/recipe.rs"]
mod recipe;

/// vkback's own part of the translator key (`shader::cache_folder`): the file that decides what a
/// stored translation holds, whole, in token form. Until 2026-12-14 translate-dir's bytes were in
/// the key, which moved at nearly every build and hid that this was missing.
fn row_hash() -> String {
    let file = "src/shader/row.rs";
    println!("cargo:rerun-if-changed={file}");
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{file}: {e}"));
    let mut h = srchash::Fnv::start();
    h.part(file, srchash::lex(&text).iter().map(String::as_str));
    h.hex()
}

fn main() {
    println!("cargo:rustc-env=VKBACK_ROW_HASH={}", row_hash());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../crates/victory-shader/build/srchash.rs");
    println!("cargo:rerun-if-changed=build/recipe.rs");
    let recipe = recipe::of(|file| {
        println!("cargo:rerun-if-changed={file}");
        std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))
    });
    println!("cargo:rustc-env=VKBACK_RECIPE={}", recipe.unwrap_or_else(|e| panic!("build/recipe.rs RECIPE: {e}")));
    let out = std::env::var("OUT_DIR").unwrap();
    let glslc = std::env::var("GLSLC").unwrap_or_else(|_| "glslc".into());
    println!("cargo:rerun-if-env-changed=GLSLC");
    println!("cargo:rerun-if-changed=shaders");
    for e in std::fs::read_dir("shaders").unwrap().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "comp") {
            continue;
        }
        println!("cargo:rerun-if-changed={}", p.display());
        let name = p.file_stem().unwrap().to_str().unwrap();
        let spv = Path::new(&out).join(format!("{name}.spv"));
        let o = Command::new(&glslc)
            .args(["--target-env=vulkan1.2", "-fshader-stage=compute"])
            .arg(&p)
            .arg("-o")
            .arg(&spv)
            .output()
            .unwrap_or_else(|e| panic!("{glslc} (shaderc) is needed to build vkback's shaders: {e}"));
        assert!(o.status.success(), "{glslc} {}: {}", p.display(), String::from_utf8_lossy(&o.stderr));
    }
    // The overlay's blend draw (src/present/blend.vert, blend.frag): SPIR-V words in a generated
    // Rust file, `include!`d by present/blend.rs.
    let mut rs = String::new();
    for (src, name) in [("blend.vert", "VERT"), ("blend.frag", "FRAG")] {
        let p = Path::new("src/present").join(src);
        println!("cargo:rerun-if-changed={}", p.display());
        let spv = Path::new(&out).join(format!("{src}.spv"));
        let o = Command::new(&glslc)
            .args(["-O", "--target-env=vulkan1.3"])
            .arg(&p)
            .arg("-o")
            .arg(&spv)
            .output()
            .unwrap_or_else(|e| panic!("{glslc} (shaderc) is needed to build vkback's shaders: {e}"));
        assert!(o.status.success(), "{glslc} {}: {}", p.display(), String::from_utf8_lossy(&o.stderr));
        let words: Vec<String> = std::fs::read(&spv)
            .unwrap()
            .chunks_exact(4)
            .map(|c| format!("{:#010x}", u32::from_le_bytes(c.try_into().unwrap())))
            .collect();
        rs += &format!("pub const {name}: &[u32] = &[{}];\n", words.join(", "));
    }
    std::fs::write(Path::new(&out).join("blend_spv.rs"), rs).unwrap();
}
