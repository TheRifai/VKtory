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

/// The recipe's name (src/marks.rs): everything in our code that decides what the driver is given for a recorded
/// pipeline, in token form. Whole files, and the parts of the two large ones, each by how it begins. More than needed
/// costs one more build ahead (the driver has it and answers at once); less, and an old mark is believed.
const RECIPE: [(&str, &[&str]); 11] = [
    ("src/pipejob.rs", &[]),
    ("src/pipestate.rs", &[]),
    ("src/layout.rs", &[]),
    ("src/viewdesc.rs", &[]),
    ("src/fmt.rs", &[]),
    ("src/coherent.rs", &[]),
    ("src/dualsrc.rs", &[]),
    ("../frame/src/gfx.rs", &[]),
    ("src/lib.rs", &["fn build_pipeline_lane(", "fn pipeline_layout(", "fn vertex_input(", "fn vs_signature("]),
    ("src/xlate.rs", &["fn rect_stage("]),
    // The device's features and extensions.
    ("../umem/src/lib.rs", &["pub fn new(cfg: Config)"]),
];

/// The item in `tokens` that begins with `start`, to the end of its body.
fn item(tokens: &[String], start: &str) -> Vec<String> {
    let start = srchash::lex(start);
    let at: Vec<usize> = (0..tokens.len()).filter(|&i| tokens[i..].starts_with(&start)).collect();
    let [at] = at[..] else { panic!("build.rs RECIPE: {start:?} is there {} times, not once: name what makes the pipelines now", at.len()) };
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().skip(at) {
        match t.as_str() {
            "{" => depth += 1,
            "}" if depth == 1 => return tokens[at..=i].to_vec(),
            "}" => depth -= 1,
            _ => {}
        }
    }
    panic!("build.rs RECIPE: {start:?} has no end");
}

fn recipe() -> String {
    let mut h = srchash::Fnv::start();
    for (file, parts) in RECIPE {
        println!("cargo:rerun-if-changed={file}");
        let text = std::fs::read_to_string(file).unwrap_or_else(|e| panic!("build.rs RECIPE: {file}: {e}"));
        let (tokens, _) = srchash::strip(&text);
        if parts.is_empty() {
            h.part(file, tokens.iter().map(String::as_str));
        }
        for p in parts {
            h.part(&format!("{file} {p}"), item(&tokens, p).iter().map(String::as_str));
        }
    }
    h.hex()
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../crates/victory-shader/build/srchash.rs");
    println!("cargo:rustc-env=VKBACK_RECIPE={}", recipe());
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
