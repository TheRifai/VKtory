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

/// The translator's `src` folder, and translate-dir's own folder.
#[cfg(test)]
fn translator_folders() -> (std::path::PathBuf, std::path::PathBuf) {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    (here.join("src"), here.join("../../greenfield/vkback/translate"))
}

/// The translator's own tree: its test files are left out, its code files are in, and no code it
/// uses lies elsewhere.
#[cfg(test)]
#[test]
fn this_crates_tree_leaves_out_its_test_files() {
    let (src, tool) = translator_folders();
    let names: Vec<String> = srchash::tree(&src, |p| std::fs::read_to_string(p).unwrap()).into_iter().map(|(rel, _)| rel).collect();
    assert!(names.iter().any(|n| n == "emit/mod.rs"), "{names:?}");
    assert!(names.iter().any(|n| n == "lib.rs"), "{names:?}");
    assert!(!names.iter().any(|n| n.ends_with("_tests.rs")), "{names:?}");
    let list = |dir: &std::path::Path| {
        let mut all = vec![];
        srchash::rs_files(dir, &mut all);
        let mut all: Vec<String> = all.iter().map(|p| p.strip_prefix(dir).unwrap().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    };
    let unseen: Vec<_> = list(&src).into_iter().filter(|n| !n.ends_with("_tests.rs") && !names.contains(n)).collect();
    assert!(unseen.is_empty(), "not in the key: {unseen:?}");
    // translate-dir's build.rs reads main.rs alone; rect-gs is another program, with its own key.
    assert_eq!(list(&tool.join("src")), ["bin/rect-gs.rs", "main.rs"], "a new file of translate-dir: add it to the key (its build.rs)");
    // Every other crate it links is in the key at its locked version. A crate of this repository
    // has no version that moves with its source (no `source` in the lock file): only these two may
    // be such, and their source is in the key.
    let lock = std::fs::read_to_string(tool.join("Cargo.lock")).unwrap();
    let ours: Vec<&str> = lock.split("[[package]]").skip(1).filter(|p| !p.contains("\nsource = ")).map(|p| p.split('"').nth(1).unwrap()).collect();
    assert_eq!(ours, ["translate-dir", "victory-shader"], "a path dependency: add its source to the key (build.rs)");
}

/// What the key leaves out ends where its test item ends: a word after any item of any file is in
/// the key. Found from the text alone (rustfmt closes an item with a `}` in the first column, and
/// an inner one at its attribute's column), not with the code that does the leaving out.
#[cfg(test)]
#[test]
fn a_word_after_any_item_of_the_translator_moves_the_key() {
    let (src, _) = translator_folders();
    let tree = srchash::tree(&src, |p| std::fs::read_to_string(p).unwrap());
    assert!(tree.len() > 20, "{} files", tree.len());
    let key = srchash::crate_hash(&tree, "manifest");
    let column = |line: &str| line.len() - line.trim_start().len();
    for (at, (rel, _)) in tree.iter().enumerate() {
        let text = std::fs::read_to_string(src.join(rel)).unwrap();
        let (mut marked, mut marks) = (String::new(), 0usize);
        for line in text.lines() {
            marked.push_str(line);
            marked.push('\n');
            if line == "}" {
                marked.push_str("a_mark_for_this_test\n");
                marks += 1;
            }
        }
        // And at the file's end, which a skip that runs on would hide first.
        marked.push_str("a_mark_for_this_test\n");
        let found = srchash::strip(&marked).0.iter().filter(|t| *t == "a_mark_for_this_test").count();
        assert_eq!(found, marks + 1, "{rel}: words the key does not see");
        let mut other = tree.clone();
        other[at].1.push("mark".to_owned());
        assert_ne!(srchash::crate_hash(&other, "manifest"), key, "{rel}");

        let lines: Vec<&str> = text.lines().collect();
        for (first, last, end) in srchash::left_out(&text) {
            assert!(lines[first - 1].trim_start().starts_with("#[cfg("), "{rel}:{first}");
            assert_eq!(column(lines[first - 1]), column(lines[last - 1]), "{rel}:{first}-{last} ends `{end}`, not at its item's end");
        }
    }
    assert_ne!(srchash::crate_hash(&tree, "another manifest"), key);
}

/// translate-dir's real files: one word, one feature, one version each move its word of the key.
#[cfg(test)]
#[test]
fn each_file_of_translate_dir_moves_its_word() {
    let (_, tool) = translator_folders();
    let [main, manifest, lock] = ["src/main.rs", "Cargo.toml", "Cargo.lock"].map(|f| std::fs::read_to_string(tool.join(f)).unwrap());
    let word = srchash::tool_hash(&main, &manifest, &lock);
    assert_eq!(srchash::tool_hash(&format!("// a comment\n{main}"), &manifest, &lock), word);
    assert_ne!(srchash::tool_hash(&format!("{main}\nfn more() {{}}\n"), &manifest, &lock), word);
    let changed = |text: &str, from: &str, to: &str| {
        assert!(text.contains(from), "no `{from}`");
        text.replacen(from, to, 1)
    };
    assert_ne!(srchash::tool_hash(&main, &changed(&manifest, "[\"diagnostics\"]", "[\"diagnostics\", \"host\"]"), &lock), word);
    assert_ne!(srchash::tool_hash(&main, &manifest, &changed(&lock, "\nversion = \"1.", "\nversion = \"9.")), word);
}

/// The list for a reader (`--ignored --nocapture`): the files left out as test-only, and in the others every
/// span left out, with its lines and last tokens. A change in what is listed here keeps the key.
#[cfg(test)]
#[test]
#[ignore = "prints a list to read"]
fn what_the_key_leaves_out() {
    let (src, tool) = translator_folders();
    let texts = std::cell::RefCell::new(std::collections::BTreeMap::new());
    let tree = srchash::tree(&src, |p| {
        let text = std::fs::read_to_string(p).unwrap();
        texts.borrow_mut().insert(p.strip_prefix(&src).unwrap().to_string_lossy().into_owned(), text.clone());
        text
    });
    for (rel, text) in texts.borrow().iter() {
        if !tree.iter().any(|(kept, _)| kept == rel) {
            println!("{rel}: the whole file");
            continue;
        }
        for (first, last, end) in srchash::left_out(text) {
            println!("{rel}:{first}-{last}: ends `{end}`");
        }
    }
    let main = std::fs::read_to_string(tool.join("src/main.rs")).unwrap();
    println!("translate-dir's main.rs: {:?}", srchash::left_out(&main));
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
