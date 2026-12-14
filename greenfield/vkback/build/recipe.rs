//! The recipe's name (src/marks.rs): everything in our code that decides what the driver is given for a recorded
//! pipeline, or which pipelines share a mark, in token form. Used by build.rs, and by the tests of marks.rs.
use super::srchash;

/// Whole files, and the parts of the larger ones, each by how it begins. More than needed costs one more build ahead
/// (the driver has it and answers at once); less, and an old mark is believed. The shaders' own code is not here: the
/// marks are kept in the translations database, whose name covers the translator (`shader::cache_folder`).
pub const RECIPE: [(&str, &[&str]); 17] = [
    ("src/pipejob.rs", &[]),
    ("src/pipestate.rs", &[]),
    ("src/layout.rs", &[]),
    ("src/viewdesc.rs", &[]),
    ("src/fmt.rs", &[]),
    ("src/coherent.rs", &[]),
    ("src/dualsrc.rs", &[]),
    ("src/shader.rs", &[]),
    ("../frame/src/gfx.rs", &[]),
    ("src/lib.rs", &["fn build_pipeline_lane(", "fn pipeline_layout(", "fn vertex_input(", "fn vs_signature(", "pub const RAW_TWIN"]),
    // The rectangle stage, and the tool that writes it (the translator's name does not cover that one).
    ("src/xlate.rs", &["fn rect_stage("]),
    ("src/shader/tools.rs", &["fn rect_make("]),
    ("translate/src/bin/rect-gs.rs", &[]),
    // The device's features and extensions, and what is made of them.
    ("../umem/src/lib.rs", &["pub fn new(cfg: Config)", "pub fn has_conservative(", "pub fn has_depth_clip_enable(", "pub fn has_custom_border_color(", "pub fn has_mutable(", "pub fn has_maintenance5("]),
    ("src/dev.rs", &["pub fn from_umem("]),
    // Which pipelines are one to a mark.
    ("src/premake.rs", &["fn biased(", "fn mark_key("]),
    ("src/warm.rs", &["fn key_of<"]),
];

/// The item in `tokens` that begins with `start`, to the end of its body or to its semicolon.
fn item(tokens: &[String], start: &str) -> Result<Vec<String>, String> {
    let begins = srchash::lex(start);
    let at: Vec<usize> = (0..tokens.len()).filter(|&i| tokens[i..].starts_with(&begins)).collect();
    let [at] = at[..] else { return Err(format!("{start:?} is there {} times, not once: name what makes the pipelines now", at.len())) };
    let mut depth = 0;
    for (i, t) in tokens.iter().enumerate().skip(at) {
        match t.as_str() {
            "{" | "(" | "[" => depth += 1,
            "}" if depth == 1 => return Ok(tokens[at..=i].to_vec()),
            "}" | ")" | "]" => depth -= 1,
            ";" if depth == 0 => return Ok(tokens[at..=i].to_vec()),
            _ => {}
        }
    }
    Err(format!("{start:?} has no end"))
}

/// The recipe's name, each file's text from `read`.
pub fn of(read: impl Fn(&str) -> Result<String, String>) -> Result<String, String> {
    let mut h = srchash::Fnv::start();
    for (file, parts) in RECIPE {
        let (tokens, _) = srchash::strip(&read(file)?);
        if parts.is_empty() {
            h.part(file, tokens.iter().map(String::as_str));
        }
        for p in parts {
            h.part(&format!("{file} {p}"), item(&tokens, p).map_err(|e| format!("{file}: {e}"))?.iter().map(String::as_str));
        }
    }
    Ok(h.hex())
}
