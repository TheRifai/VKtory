//! The list of functions in the translator key (`build/stores.rs`) is written by hand: these tests
//! find a function that belongs in it and is not there. Without the key's part of it, a change
//! would go on using the rows made before it, in silence.

use std::collections::{BTreeMap, BTreeSet};

#[path = "../../../../crates/victory-shader/build/srchash.rs"]
mod srchash;
#[path = "../../build/stores.rs"]
mod stores;

/// What a `STORES` function calls and the key leaves out, each with its reason. A name with a dot
/// or a path in front is such a call; those of the standard library are here because vkback has a
/// function of that name too.
const NOT_IN_KEY: [(&str, &str); 17] = [
    ("spirv_words", "checks, changes nothing"),
    (".container", "reads the input"),
    (".scratch_new", "makes an empty folder"),
    (".store", "hands a finished row to the writer"),
    ("db_error", "counts and logs"),
    ("shaderdb::with", "opens the database"),
    ("fs::read", "std"),
    ("fs::write", "std"),
    ("Command::new", "std"),
    ("Arc::new", "std"),
    (".collect", "std"),
    (".get", "std"),
    (".is_empty", "std"),
    (".iter", "std"),
    (".lines", "std"),
    (".push", "std"),
    (".trim", "std"),
];

/// Functions that start a program and make no row.
const START_NO_TRANSLATION: [(&str, &str); 6] = [
    ("src/shader.rs", "converter"),            // asks the loader which library is used
    ("src/shader.rs", "check_probe_bindings"), // asks the probe for its bindings
    ("src/shader.rs", "cache_folder"),         // asks translate-dir for its words of the key
    ("src/lib.rs", "patch_mesh_debug"),        // a debug patch of SPIR-V already read, in memory only
    ("src/bin/vk-mutprobe.rs", "assemble"),    // a tool with no database
    ("src/bin/vk-xlcost.rs", "one"),           // the same
];

/// Functions that name a row and did not make what is in it.
const PASS_ON: [(&str, &str); 3] = [
    ("src/shader/tools.rs", "rect_gs"), // `rect_make`'s bytes as they are
    ("src/shader/tools.rs", "written"), // reads a row that is in the database now
    ("src/bin/vk-store.rs", "import_translations"), // rows of an older cache folder
];

/// vkback's own source in token form, test code left out: (path, tokens).
fn source() -> Vec<(String, Vec<String>)> {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let all = srchash::tree(&src, |p| std::fs::read_to_string(p).unwrap());
    all.into_iter().filter(|(f, _)| !f.ends_with("tests.rs")).map(|(f, t)| (format!("src/{f}"), t)).collect()
}

/// Whether function `f` of `file` is in the key.
fn in_key(file: &str, f: &str) -> bool {
    stores::STORES.iter().any(|(at, names)| *at == file && names.contains(&f))
}

fn among(list: &[(&str, &str)], file: &str, f: &str) -> bool {
    list.iter().any(|(a, b)| *a == file && *b == f)
}

/// The function each token of `t` stands in: the innermost, "" outside of any.
fn inside(t: &[String]) -> Vec<String> {
    // `round`: brackets open in a signature, where a `;` can stand (`[u8; 4]`).
    let (mut open, mut depth, mut round, mut next) = (vec![], 0usize, 0usize, None::<String>);
    let mut out = vec![];
    for (i, x) in t.iter().enumerate() {
        if i > 0 && t[i - 1] == "fn" && x != "(" {
            (next, round) = (Some(x.clone()), 0);
        }
        match x.as_str() {
            "{" => {
                depth += 1;
                if let Some(name) = next.take() {
                    open.push((name, depth));
                }
            }
            "(" | "[" => round += 1,
            ")" | "]" => round = round.saturating_sub(1),
            // A signature without a body (a trait's, an extern block's).
            ";" if round == 0 => next = None,
            _ => {}
        }
        out.push(open.last().map_or_else(String::new, |(n, _): &(String, usize)| n.clone()));
        if x == "}" {
            if open.last().is_some_and(|(_, d)| *d == depth) {
                open.pop();
            }
            depth -= 1;
        }
    }
    out
}

/// Where `what` (tokens in a row) stands in `tree`: "file: function".
fn places(tree: &[(String, Vec<String>)], what: &[&str]) -> Vec<(String, String)> {
    tree.iter()
        .flat_map(|(file, t)| {
            let f = inside(t);
            (0..t.len().saturating_sub(what.len() - 1)).filter(|&i| what.iter().enumerate().all(|(k, w)| t[i + k] == *w)).map(|i| (file.clone(), f[i].clone())).collect::<Vec<_>>()
        })
        .collect()
}

/// The calls in `body` of functions in `own`, as `NOT_IN_KEY` writes them.
fn calls(body: &[String], own: &BTreeSet<&str>) -> BTreeSet<String> {
    let passed_on = ["map", "map_err", "and_then", "filter_map", "flat_map", "for_each", "then"];
    (1..body.len().saturating_sub(1))
        .filter(|&i| own.contains(body[i].as_str()) && body[i - 1] != "fn")
        .filter(|&i| body[i + 1] == "(" || body[i + 1].starts_with("::<") || (body[i - 1] == "(" && body[i + 1] == ")" && i > 1 && passed_on.contains(&body[i - 2].as_str())))
        .map(|i| match body[i - 1].as_str() {
            p if p.ends_with("::") && i > 1 => format!("{}::{}", body[i - 2], body[i]),
            p if p.ends_with('.') => format!(".{}", body[i]),
            _ => body[i].clone(),
        })
        .collect()
}

#[test]
fn only_a_function_in_the_key_starts_a_translation_tool() {
    let starts = places(&source(), &["Command", "::", "new"]);
    assert!(starts.iter().any(|(_, f)| f == "run_translate_dir") && starts.iter().any(|(_, f)| f == "probe_one"), "{starts:?}");
    for (file, f) in &starts {
        assert!(in_key(file, f) || among(&START_NO_TRANSLATION, file, f), "{file}: `{f}` starts a program: in the key (build/stores.rs), or does it make no row?");
    }
    for (file, f) in START_NO_TRANSLATION {
        assert!(starts.iter().any(|(a, s)| *a == file && *s == f), "{file}: {f} starts nothing any more: take it out");
    }
}

#[test]
fn what_a_function_in_the_key_calls_is_decided() {
    let tree = source();
    let known: BTreeSet<&str> = stores::STORES.iter().flat_map(|(_, names)| names.iter().copied()).collect();
    let own: BTreeSet<&str> = tree.iter().flat_map(|(_, t)| t.windows(2)).filter(|w| w[0] == "fn" && w[1] != "(").map(|w| w[1].as_str()).collect();
    // Constants and tables of ours: a value the key would not see.
    let values: BTreeSet<&str> = tree
        .iter()
        .flat_map(|(_, t)| t.windows(2))
        .filter(|w| (w[0] == "const" || w[0] == "static") && w[1].len() > 1 && w[1].bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
        .map(|w| w[1].as_str())
        .collect();
    assert!(values.contains("SPIRV_MAGIC"));
    let reasons: BTreeMap<&str, &str> = NOT_IN_KEY.into_iter().collect();
    let mut used = BTreeSet::new();
    for (file, names) in stores::STORES {
        let t = &tree.iter().find(|(f, _)| f == file).unwrap().1;
        let f = inside(t);
        for name in names {
            let body: Vec<String> = t.iter().zip(&f).filter(|(_, f)| f == name).map(|(t, _)| t.clone()).collect();
            assert!(body.len() > 2, "{name}");
            let read: Vec<_> = body.iter().filter(|x| values.contains(x.as_str())).collect();
            assert!(read.is_empty(), "`{name}` reads {read:?}: its value is not in the key; write it in the function, or give the key a part for it");
            for call in calls(&body, &own) {
                let bare = call.rsplit(['.', ':']).next().unwrap();
                assert!(known.contains(bare) || reasons.contains_key(call.as_str()), "`{name}` calls `{call}`: in the key (build/stores.rs) or not (NOT_IN_KEY, with the reason)?");
                used.insert(call);
            }
        }
    }
    for (call, _) in NOT_IN_KEY {
        assert!(used.contains(call), "{call} is not called any more: take it out");
    }
}

#[test]
fn only_a_function_in_the_key_makes_a_row() {
    let tree = source();
    for row in [&["Made", "{"][..], &["Write", "::", "Shader", "{"], &["Write", "::", "RectGs", "{"], &["Write", "::", "Dxil", "{"]] {
        // shaderdb.rs takes rows apart to write them; outside a function stand the type and its impl.
        let made: Vec<_> = places(&tree, row).into_iter().filter(|(file, f)| file != "src/shaderdb.rs" && !f.is_empty()).collect();
        assert!(!made.is_empty(), "{row:?}");
        for (file, f) in &made {
            assert!(in_key(file, f) || among(&PASS_ON, file, f), "{file}: `{f}` makes a row ({}): in the key (build/stores.rs), or does it pass one on?", row.concat());
        }
    }
}

#[test]
fn the_tests_see_calls_and_places() {
    let own = BTreeSet::from(["a", "b", "new", "c"]);
    let text = "fn x(b: [u32; 2]) { let f: fn(u32) = y; a(b); s.b(1); Own::new(); r.map(c); q::a::<u8>(); } trait T { fn s(&self); } fn z() { fn w() { b() } a }";
    let t = srchash::lex(text);
    let f = inside(&t);
    let body = |n: &str| t.iter().zip(&f).filter(|(_, f)| *f == n).map(|(t, _)| t.clone()).collect::<Vec<_>>();
    assert_eq!(calls(&body("x"), &own).into_iter().collect::<Vec<_>>(), [".b", "Own::new", "a", "c", "q::a"]);
    assert_eq!(body("w"), ["{", "b", "(", ")", "}"]);
    assert_eq!(body("z"), ["{", "fn", "w", "(", ")", "a", "}"]);
    assert_eq!(body("s"), Vec::<String>::new());
    assert_eq!(places(&[("f.rs".into(), t)], &["b", "("]), [("f.rs".to_owned(), "x".to_owned()), ("f.rs".into(), "w".into())]);
}
