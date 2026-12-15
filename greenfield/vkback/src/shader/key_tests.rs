//! What a stored translation holds is decided in row.rs, and the whole of row.rs is in the
//! translator key (build.rs). Four rules keep it so; without them a change elsewhere could go on
//! using the rows made before it, in silence:
//!
//! 1. No other file starts a program, but for the places named here, which make no row.
//! 2. No other file makes or takes apart a translation's row, but for the places named here.
//! 3. row.rs takes nothing from elsewhere that is not named here: no path into the rest of this
//!    repository, no crate but those named, no macro, attribute or derived trait but those named.
//! 4. No other file has an `impl` for a type of row.rs: a method needs no path, so rule 3 would not
//!    see row.rs call it.
//!
//! "Other file": vkback's source and vkback-unix's, test code left out. Rules 1 and 2 count by
//! file, so a call moved inside a file passes them. What the rules and the key do not see at all is
//! listed in docs/tools.md, "What the key does not see".

use std::collections::{BTreeMap, BTreeSet};

#[path = "../../../../crates/victory-shader/build/srchash.rs"]
mod srchash;

const ROW: &str = "src/shader/row.rs";

/// Rule 1: (file, how many programs it starts). None of them makes a row.
const STARTS: [(&str, usize); 4] = [
    ("src/shader.rs", 3),          // for the key: the loader's answer, the probe's bindings, translate-dir's words
    ("src/lib.rs", 2),             // `patch_mesh_debug`: a debug patch of SPIR-V already read, in memory only
    ("src/bin/vk-mutprobe.rs", 1), // a tool without a database
    ("src/bin/vk-xlcost.rs", 1),   // the same
];

/// Rule 2: (file, how often it names a translation's row).
const ROWS: [(&str, usize); 2] = [
    ("src/shader/tools.rs", 1), // `Mem::written` looks at a row that is in the database now
    ("src/bin/vk-store.rs", 2), // `import` takes over the rows of an older cache folder: shaders, rectangle stages
];

/// Rule 3: what row.rs takes from the rest of vkback: plain data and checks that change nothing.
/// A method needs no path, so a type with methods that decide something belongs in row.rs.
const TAKES: [&str; 2] = [
    "crate::shaderdb::Write", // the row's type: data
    "super::spirv_words",     // a check: an error for SPIR-V that is not whole
];
/// The crates whose paths row.rs may name; their version is in the lock file. Not ours (no lock
/// file holds their source), not `libc` (`getenv`).
const CRATES: [&str; 3] = ["std", "serde_json", "blake3"];
/// And the macros, attributes and derived traits it uses (`include!`, `env!`, one of ours;
/// `#[path]`, `#[cfg]`; a derive from a crate of macros).
const MACROS: [&str; 3] = ["format", "vec", "serde_json::json"];
const ATTRIBUTES: [&str; 1] = ["derive"];
const DERIVES: [&str; 6] = ["Clone", "Copy", "Debug", "Default", "PartialEq", "Eq"];
/// Types in std's paths that start lowercase.
const PRIMITIVES: [&str; 14] = ["u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "f32", "f64", "str", "char"];

fn read(file: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
}

/// vkback's own source and vkback-unix's in token form, test code left out: (path, tokens).
fn source() -> Vec<(String, Vec<String>)> {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut all = vec![];
    // vkback-unix is one file today; the file that must be there is named, so a wrong folder fails.
    for (dir, name, must) in [(here.join("src"), "src", "shader.rs"), (here.join("../wine/vkback-unix/src"), "vkback-unix/src", "lib.rs")] {
        let tree = srchash::tree(&dir, |p| std::fs::read_to_string(p).unwrap());
        assert!(tree.iter().any(|(f, t)| f == must && t.len() > 100), "{} has no {must}", dir.display());
        all.extend(tree.into_iter().filter(|(f, _)| !f.ends_with("tests.rs")).map(|(f, t)| (format!("{name}/{f}"), t)));
    }
    all
}

/// The names in `t`, each with its whole path (`a::b`, `a::*`, `a::{`) and the index of the token
/// after it.
fn names(t: &[String]) -> Vec<(String, usize)> {
    let word = |i: usize| t.get(i).is_some_and(|x| x.starts_with(|c: char| c.is_alphabetic() || c == '_'));
    let (mut out, mut i) = (vec![], 0);
    while i < t.len() {
        let at = i;
        i += 1;
        if word(at) {
            while t.get(i).is_some_and(|x| x.starts_with("::")) {
                i += 1;
                if t[i - 1] == "::" && (word(i) || t.get(i).is_some_and(|x| x == "{")) {
                    i += 1;
                }
            }
            out.push((t[at..i].concat(), i));
        }
    }
    out
}

/// How often each file of `tree` but row.rs has a name that `is` says yes to.
fn count(tree: &[(String, Vec<String>)], is: impl Fn(&str) -> bool) -> BTreeMap<&str, usize> {
    let of = |t: &[String]| names(t).iter().filter(|(n, _)| is(n)).count();
    tree.iter().map(|(f, t)| (f.as_str(), of(t))).filter(|(f, n)| *f != ROW && *n > 0).collect()
}

fn starts(name: &str) -> bool {
    name.contains("Command::")
}

fn names_a_row(name: &str) -> bool {
    name.split_once("Write::").is_some_and(|(_, what)| ["Shader", "Dxil", "RectGs", "*", "{"].iter().any(|r| what.starts_with(r)))
}

/// What breaks rule 3 in `t`, row.rs's tokens.
fn takes(t: &[String]) -> Vec<String> {
    let mut bad = vec![];
    for (name, next) in names(t) {
        let root = name.split("::").next().unwrap();
        let bracket = t.get(next + 1).is_some_and(|x| ["(", "[", "{"].contains(&x.as_str()));
        // Ours wherever `crate` or `super` stands in the path (`self::super::x` too); `pub(super)` takes nothing.
        let ours = name.split("::").any(|w| ["crate", "super"].contains(&w)) && !(name == root && t.get(next).is_some_and(|x| x == ")"));
        // A module or crate (lowercase) before `::`; not `collect::<T>`.
        let other = !ours && name.starts_with(char::is_lowercase) && name.starts_with(&format!("{root}::")) && !name.starts_with(&format!("{root}::<"));
        if ours && !TAKES.contains(&name.as_str())
            || other && !CRATES.contains(&root) && !PRIMITIVES.contains(&root) && root != "self"
            || name.split("::").any(|w| ["mod", "env", "extern"].contains(&w))
            || t.get(next).is_some_and(|x| x == "!") && bracket && !MACROS.contains(&name.as_str())
        {
            bad.push(name);
        }
    }
    // `#[name`, `#![name`.
    for (i, w) in t.windows(3).enumerate().filter(|(_, w)| (w[0].ends_with('#') || w[0].ends_with("#!")) && w[1] == "[") {
        if !ATTRIBUTES.contains(&w[2].as_str()) {
            bad.push(format!("#[{}]", w[2]));
        } else if w[2] == "derive" {
            let traits = t[i + 3..].iter().take_while(|x| *x != "]").filter(|x| x.starts_with(char::is_alphabetic));
            bad.extend(traits.filter(|x| !DERIVES.contains(&x.as_str())).map(|x| format!("derive({x})")));
        }
    }
    bad
}

/// The types row.rs defines.
fn types(t: &[String]) -> BTreeSet<String> {
    t.windows(2).filter(|w| ["struct", "enum", "union", "trait", "type"].contains(&w[0].as_str())).map(|w| w[1].clone()).collect()
}

/// Rule 4: each `impl` in `tree` but row.rs that names a type of `ours` before its block.
fn impls(tree: &[(String, Vec<String>)], ours: &BTreeSet<String>) -> Vec<String> {
    let mut bad = vec![];
    for (f, t) in tree.iter().filter(|(f, _)| f != ROW) {
        for i in (0..t.len()).filter(|&i| t[i] == "impl") {
            let head: Vec<&str> = t[i..].iter().take_while(|x| *x != "{" && *x != ";").map(String::as_str).collect();
            if head.iter().any(|x| ours.contains(*x)) {
                bad.push(format!("{f}: {}", head.join(" ")));
            }
        }
    }
    bad
}

#[test]
fn rule_1_no_other_file_starts_a_translation_tool() {
    let tree = source();
    assert_eq!(count(&tree, starts), BTreeMap::from(STARTS), "a program started for a translation belongs in {ROW}; one that makes no row is counted here");
}

#[test]
fn rule_2_no_other_file_makes_a_row() {
    let mut tree = source();
    // The writer and the type itself.
    tree.retain(|(f, _)| f != "src/shaderdb.rs");
    assert_eq!(count(&tree, names_a_row), BTreeMap::from(ROWS), "a translation's row is made in {ROW}");
}

#[test]
fn rule_3_row_rs_takes_only_what_is_named() {
    // With its test code, if it had any: the key takes the whole file.
    let t = srchash::lex(&read(ROW));
    assert_eq!(takes(&t), Vec::<String>::new(), "the key does not see what {ROW} takes from elsewhere: move it into the file, or name it here if it decides nothing");
    let used: BTreeSet<String> = names(&t).into_iter().map(|(n, _)| n).collect();
    for name in TAKES.iter().chain(&MACROS).chain(&ATTRIBUTES).chain(&CRATES[1..]) {
        assert!(used.iter().any(|u| u == name || u.starts_with(&format!("{name}::"))), "{name} is not used any more: take it out");
    }
}

#[test]
fn rule_4_no_other_file_has_an_impl_for_a_type_of_row_rs() {
    let ours = types(&srchash::lex(&read(ROW)));
    assert!(["Host", "Waves", "Made", "Programs"].iter().all(|x| ours.contains(*x)), "{ours:?}");
    assert_eq!(impls(&source(), &ours), Vec::<String>::new(), "a method of a type of {ROW} is called there without a path: write it in {ROW}, or as a function that takes the type");
}

#[test]
fn the_rules_see_each_way_in() {
    let found = |text: &str| takes(&srchash::lex(text)).join(" ");
    for (text, name) in [
        ("use crate::fmt::helper;", "crate::fmt::helper"),
        ("use crate::fmt::*;", "crate::fmt::*"),
        ("use super::{spirv_words, stem};", "super::{"),
        ("use super::super::fmt;", "super::super::fmt"),
        ("use self::super::fmt;", "self::super::fmt"),
        ("fn f() { self::super::spirv_words(w) }", "self::super::spirv_words"),
        ("fn f() { g(super::MAGIC) }", "super::MAGIC"),
        ("use umem::loud;", "umem::loud"),
        ("fn f() { unsafe { libc::getenv(p) } }", "libc::getenv"),
        ("use ash::vk;", "ash::vk"),
        ("#[derive(Clone, serde::Serialize)] struct A;", "serde::Serialize derive(serde) derive(Serialize)"),
        ("#[derive(Debug, Hidden)] struct A;", "derive(Hidden)"),
        ("mod part;", "mod"),
        ("#[path = \"x.rs\"] struct A;", "#[path]"),
        ("#[cfg(feature = \"x\")] struct A;", "#[cfg]"),
        ("const A: &str = include_str!(\"x\");", "include_str"),
        ("fn f() { envc!(\"X\"); }", "envc"),
        ("fn f() { std::env::var(\"X\") }", "std::env::var"),
        ("use std::{env, fs};", "env"),
        ("const A: &str = env!(\"X\");", "env"),
    ] {
        assert_eq!(found(text), name, "{text}");
    }
    assert_eq!(found("use crate::shaderdb::Write; use super::spirv_words; #[derive(Clone, Copy)] pub(super) struct A; pub(crate) fn f() { if !a { format!(\"{b}\") } c != d; serde_json::json!({}); std::fs::read(x); u32::from_le_bytes(y); v.iter().collect::<Vec<_>>(); blake3::hash(z) }"), "");
    let ours = types(&srchash::lex("pub struct Host; enum E { A } pub(super) struct Made { a: u8 } fn f() {}"));
    assert_eq!(ours, BTreeSet::from(["E", "Host", "Made"].map(String::from)));
    let tree = [("src/a.rs".to_owned(), srchash::lex("impl Host { fn of() {} } impl std::fmt::Display for Made {} impl<T> From<E> for T {} impl Other {} fn g(x: impl Fn()) {}"))];
    assert_eq!(impls(&tree, &ours).len(), 3);
    let one = |text: &str| [("src/a.rs".to_owned(), srchash::lex(text))];
    assert_eq!(count(&one("use std::process::Command; fn f() { Command::new(a); std::process::Command::new(b); x.command() }"), starts), BTreeMap::from([("src/a.rs", 2)]));
    assert_eq!(count(&one("use crate::shaderdb::Write::*; fn f() { Write::Shader { a }; shaderdb::Write::RectGs { .. }; Write::ForgetShader { b } }"), names_a_row), BTreeMap::from([("src/a.rs", 3)]));
}
