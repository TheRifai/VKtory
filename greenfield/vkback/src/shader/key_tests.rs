//! What a stored translation holds is decided in row.rs, and the whole of row.rs is in the
//! translator key (build.rs). Three rules keep it so; without them a change elsewhere could go on
//! using the rows made before it, in silence:
//!
//! 1. No other file starts a program, but for the places named here, which make no row.
//! 2. No other file makes or takes apart a translation's row, but for the places named here.
//! 3. row.rs takes nothing from the rest of this repository that is not named here.
//!
//! Not seen: what the database's writer does to a row (shaderdb.rs), another version of a crate
//! such as serde_json, and an import that hides a name on purpose (docs/tools.md says what that
//! leaves open).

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
/// And the macros and attributes it uses (`include!`, `env!`, one of ours; `#[path]`, `#[cfg]`).
const MACROS: [&str; 3] = ["format", "vec", "serde_json::json"];
const ATTRIBUTES: [&str; 1] = ["derive"];

fn read(file: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap()
}

/// vkback's own source in token form, test code left out: (path, tokens).
fn source() -> Vec<(String, Vec<String>)> {
    let all = srchash::tree(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), |p| std::fs::read_to_string(p).unwrap());
    all.into_iter().filter(|(f, _)| !f.ends_with("tests.rs")).map(|(f, t)| (format!("src/{f}"), t)).collect()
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

/// What breaks rule 3 in `t`, row.rs's tokens; `crates` are this repository's own.
fn takes(t: &[String], crates: &BTreeSet<String>) -> Vec<String> {
    let mut bad = vec![];
    for (name, next) in names(t) {
        let root = name.split("::").next().unwrap();
        let bracket = t.get(next + 1).is_some_and(|x| ["(", "[", "{"].contains(&x.as_str()));
        // `pub(super)` takes nothing.
        let ours = ["crate", "super"].contains(&root) && !(name == root && t.get(next).is_some_and(|x| x == ")")) || name.contains("::") && crates.contains(root);
        if ours && !TAKES.contains(&name.as_str())
            || name.split("::").any(|w| ["mod", "env", "extern"].contains(&w))
            || t.get(next).is_some_and(|x| x == "!") && bracket && !MACROS.contains(&name.as_str())
        {
            bad.push(name);
        }
    }
    // `#[name`, `#![name`.
    bad.extend(t.windows(3).filter(|w| w[0].ends_with('#') || w[0].ends_with("#!")).filter(|w| w[1] == "[" && !ATTRIBUTES.contains(&w[2].as_str())).map(|w| format!("#[{}]", w[2])));
    bad
}

/// The crates of this repository that vkback can name: no lock file holds their source.
fn own_crates() -> BTreeSet<String> {
    let own: BTreeSet<String> = read("Cargo.toml").lines().filter(|l| l.contains("path = ")).filter_map(|l| Some(l.split_once(" = ")?.0.replace('-', "_"))).collect();
    assert!(own.contains("umem"), "{own:?}");
    own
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
    assert_eq!(takes(&t, &own_crates()), Vec::<String>::new(), "the key does not see what {ROW} takes from elsewhere: move it into the file, or name it here if it decides nothing");
    let used: BTreeSet<String> = names(&t).into_iter().map(|(n, _)| n).collect();
    for name in TAKES.iter().chain(&MACROS).chain(&ATTRIBUTES) {
        assert!(used.contains(*name), "{name} is not used any more: take it out");
    }
}

#[test]
fn the_rules_see_each_way_in() {
    let own = BTreeSet::from(["umem".to_owned()]);
    let found = |text: &str| takes(&srchash::lex(text), &own).join(" ");
    for (text, name) in [
        ("use crate::fmt::helper;", "crate::fmt::helper"),
        ("use crate::fmt::*;", "crate::fmt::*"),
        ("use super::{spirv_words, stem};", "super::{"),
        ("use super::super::fmt;", "super::super::fmt"),
        ("fn f() { g(super::MAGIC) }", "super::MAGIC"),
        ("use umem::loud;", "umem::loud"),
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
    assert_eq!(found("use crate::shaderdb::Write; use super::spirv_words; #[derive(Clone)] pub(super) struct A; pub(crate) fn f() { if !a { format!(\"{b}\") } c != d; serde_json::json!({}) }"), "");
    let one = |text: &str| [("src/a.rs".to_owned(), srchash::lex(text))];
    assert_eq!(count(&one("use std::process::Command; fn f() { Command::new(a); std::process::Command::new(b); x.command() }"), starts), BTreeMap::from([("src/a.rs", 2)]));
    assert_eq!(count(&one("use crate::shaderdb::Write::*; fn f() { Write::Shader { a }; shaderdb::Write::RectGs { .. }; Write::ForgetShader { b } }"), names_a_row), BTreeMap::from([("src/a.rs", 3)]));
}
