//! The list of functions in the translator key (`build/stores.rs`) is written by hand: these tests
//! find a function that belongs in it and is not there. Without the key's part of it, a change
//! would go on using the rows made before it, in silence.

use std::collections::BTreeSet;

#[path = "../../../../crates/victory-shader/build/srchash.rs"]
mod srchash;
#[path = "../../build/stores.rs"]
mod stores;

/// What a `STORES` function calls and the key leaves out, each with its reason, as `calls` writes
/// it: `.name` is a method of anything. Those of the standard library are here because vkback has a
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

/// Calls of a name that is in the key, where the call does not say that it means ours (`self.name`,
/// `Self::name` and the bare name do): with what stands before the dot or the path, and what it is.
const SAME_NAME: [(&str, &str); 7] = [
    ("host.args", "in the key"),
    ("host.probe_args", "in the key"),
    ("w.keep_in_meta", "in the key"),
    ("Waves::from_probe", "in the key"),
    ("fmt::input_signature", "in the key"),
    (").args", "std, Command's"),
    ("d.dxil", "shaderdb's: reads a row"),
];

/// The variables of a `STORES` function that have the name of a function of vkback's.
const VARIABLES: [(&str, &[&str]); 10] = [
    ("from_probe", &["line"]),
    ("interface", &["rows"]),
    ("run_translate_dir", &["from"]),
    ("translate_one", &["container", "dir", "e"]),
    ("make_in", &["container", "dir"]),
    ("entry_from", &["container", "e"]),
    ("probe_one", &["base", "container", "dir", "dxil", "e", "said", "spirv"]),
    ("dxil", &["dir", "dxil", "e"]),
    ("rect_make", &["bytes", "dir", "e", "said"]),
    ("input_signature", &["at", "container", "e"]),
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
            // A block in a signature (`[u8; const { 4 }]`) is not the body.
            "{" if next.is_none() || round == 0 => {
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
        if x == "}" && (next.is_none() || round == 0) {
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

/// The calls in `body` of functions in `own`, as (what stands before the dot or the path, the name
/// with the dot or the path): `a.b.c()` is ("b", ".c"), `x::y::z()` ("y", "y::z"), `f()` ("", "f").
fn calls(body: &[String], own: &BTreeSet<&str>) -> BTreeSet<(String, String)> {
    (1..body.len().saturating_sub(1))
        .filter(|&i| own.contains(body[i].as_str()) && body[i - 1] != "fn" && (body[i + 1] == "(" || body[i + 1].starts_with("::<")))
        .map(|i| match body[i - 1].as_str() {
            p if p.ends_with("::") && i > 1 => (body[i - 2].clone(), format!("{}::{}", body[i - 2], body[i])),
            p if p.ends_with('.') && i > 1 => (body[i - 2].clone(), format!(".{}", body[i])),
            _ => (String::new(), body[i].clone()),
        })
        .collect()
}

/// Names in `body` of functions in `own` that are no call: a variable, or a function handed on
/// (`.map(helper)`, `.map(Self::helper)`). Not the fields (`x.name`, `name: value`).
fn named(body: &[String], own: &BTreeSet<&str>) -> BTreeSet<String> {
    (1..body.len().saturating_sub(1))
        .filter(|&i| own.contains(body[i].as_str()) && body[i - 1] != "fn" && body[i + 1] != "(" && body[i + 1] != ":" && !body[i + 1].starts_with("::"))
        .filter(|&i| !body[i - 1].ends_with('.') || body[i - 1].ends_with(".."))
        .map(|i| body[i].clone())
        .collect()
}

/// The names in `body`: its words, and those in the braces of its strings (`format!("{NAME}")`).
fn words(body: &[String]) -> BTreeSet<String> {
    let word = |s: &str| s.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>();
    body.iter().flat_map(|t| if t.contains('"') { t.split('{').skip(1).map(word).collect() } else { vec![t.clone()] }).collect()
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
    let after = |words: &[&str]| -> BTreeSet<&str> { tree.iter().flat_map(|(_, t)| t.windows(2)).filter(|w| words.contains(&w[0].as_str()) && w[1] != "(").map(|w| w[1].as_str()).collect() };
    let own = after(&["fn"]);
    // Constants and tables of ours: a value the key would not see.
    let mut values = after(&["const", "static"]);
    values.retain(|v| v.len() > 1 && v.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'));
    assert!(values.contains("SPIRV_MAGIC") && values.contains("CONVERTER"));
    let (mut used, mut variables, mut undecided) = (BTreeSet::new(), BTreeSet::new(), vec![]);
    for (file, names) in stores::STORES {
        let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        for name in names {
            // The tokens build.rs puts into the key.
            let body = srchash::functions(&text, &[name]);
            let read: Vec<_> = words(&body).into_iter().filter(|x| values.contains(x.as_str())).collect();
            assert!(read.is_empty(), "`{name}` reads {read:?}: its value is not in the key; write it in the function, or give the key a part for it");
            for (before, call) in calls(&body, &own) {
                let bare = call.rsplit(['.', ':']).next().unwrap();
                if known.contains(bare) && (call == bare || before == "self" || before == "Self") {
                    continue;
                }
                let (list, full) = if known.contains(bare) { (&SAME_NAME[..], format!("{before}{}", call.trim_start_matches(before.as_str()))) } else { (&NOT_IN_KEY[..], call) };
                if !list.iter().any(|(c, _)| *c == full) {
                    undecided.push(format!("`{name}` calls `{full}`"));
                }
                used.insert(full);
            }
            for x in named(&body, &own) {
                if !VARIABLES.iter().any(|(f, names)| f == name && names.contains(&x.as_str())) {
                    undecided.push(format!("`{name}` names `{x}` without a call (handed on, or a variable?)"));
                }
                variables.insert((name.to_string(), x));
            }
        }
    }
    assert!(undecided.is_empty(), "functions of ours: in the key (build/stores.rs), or not (the lists here, with the reason)?\n{}", undecided.join("\n"));
    for (call, _) in NOT_IN_KEY.iter().chain(&SAME_NAME) {
        assert!(used.contains(*call), "{call} is not called any more: take it out");
    }
    for (f, x) in VARIABLES.iter().flat_map(|(f, names)| names.iter().map(move |x| (f, x))) {
        assert!(variables.contains(&(f.to_string(), x.to_string())), "{f} has no {x} any more: take it out");
    }
}

/// What reads the tools' answer is in the key too: whoever calls `probe_one` or `translate_one`.
#[test]
fn only_a_function_in_the_key_reads_the_tools_answer() {
    for tool in ["probe_one", "translate_one"] {
        let at: Vec<_> = places(&source(), &[tool, "("]).into_iter().filter(|(_, f)| !f.is_empty()).collect();
        assert!(!at.is_empty(), "{tool}");
        for (file, f) in at {
            assert!(in_key(&file, &f), "{file}: `{f}` calls {tool}: put it into the key (build/stores.rs)");
        }
    }
}

#[test]
fn only_a_function_in_the_key_makes_a_row() {
    let tree = source();
    let mut passed = BTreeSet::new();
    for row in [&["Made", "{"][..], &["Write", "::", "Shader", "{"], &["Write", "::", "RectGs", "{"], &["Write", "::", "Dxil", "{"]] {
        // shaderdb.rs takes rows apart to write them; outside a function stand the type and its impl.
        let made: Vec<_> = places(&tree, row).into_iter().filter(|(file, f)| file != "src/shaderdb.rs" && !f.is_empty()).collect();
        assert!(!made.is_empty(), "{row:?}");
        for (file, f) in &made {
            assert!(in_key(file, f) || among(&PASS_ON, file, f), "{file}: `{f}` makes a row ({}): in the key (build/stores.rs), or does it pass one on?", row.concat());
        }
        passed.extend(made);
    }
    for (file, f) in PASS_ON {
        assert!(passed.contains(&(file.to_string(), f.to_string())), "{file}: {f} names no row any more: take it out");
    }
}

#[test]
fn the_tests_see_calls_and_places() {
    let own = BTreeSet::from(["a", "b", "new", "c", "v"]);
    let text = "fn x(b: [u32; const { 2 }]) { let f: fn(u32) = y; a(b); s.b(1); Own::new(); r.map(c); r.or_else(Self::c); q::a::<u8>(); x.v = 1; fn n() { a() } } \
                trait T { fn s(&self); } fn z() { fn w() { b() } a }";
    let t = srchash::lex(text);
    let f = inside(&t);
    let body = |n: &str| t.iter().zip(&f).filter(|(_, f)| *f == n).map(|(t, _)| t.clone()).collect::<Vec<_>>();
    let x = srchash::functions(text, &["x"]);
    assert_eq!(calls(&x, &own).into_iter().map(|(_, c)| c).collect::<Vec<_>>(), ["a", "Own::new", "q::a", ".b"]);
    assert_eq!(named(&x, &own).into_iter().collect::<Vec<_>>(), ["b", "c"]);
    assert_eq!(words(&srchash::lex("A + f(\"{B:>3} {{ {c}\", r#\"{D}\"#)")).into_iter().filter(|w| w.len() == 1 && w.chars().all(char::is_alphabetic)).collect::<Vec<_>>(), ["A", "B", "D", "c", "f"]);
    assert_eq!(body("w"), ["{", "b", "(", ")", "}"]);
    assert_eq!(body("z"), ["{", "fn", "w", "(", ")", "a", "}"]);
    assert_eq!(body("s"), Vec::<String>::new());
    assert_eq!(places(&[("f.rs".into(), t)], &["b", "("]), [("f.rs".to_owned(), "x".to_owned()), ("f.rs".into(), "w".into())]);
}
