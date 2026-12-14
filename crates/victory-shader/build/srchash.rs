//! The token form of Rust source, for the translator's cache key: comments, doc comments,
//! whitespace and test-only code (`#[cfg(test)]`, `#[cfg(all(test, ...))]` items and the module
//! files they declare) leave the key alone; a change to any other token moves it. A rebuild
//! after a comment or a test change keeps every cached translation (each key is ~1 GB, and making
//! it again takes ~4 minutes of CPU). What is left out could hide a change: `left_out` lists it.
//!
//! Shared by victory-shader's build.rs (its `src`), translate-dir's (its own source,
//! `Cargo.toml` and `Cargo.lock`, which pin every dependency of the translator) and vkback's (the
//! functions that decide what a stored translation holds), through `#[path]`; victory-shader's tests include it too. Each user takes a part, hence the
//! `dead_code` allowance. Idea after larp-amd `2e27d2c` / KittyGasm `71eda57` (they parse with
//! `syn`); this is our own lexer, so the build scripts need no dependency.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// FNV-1a, 64 bits, two lanes with different offsets: a mismatch only costs a cache miss, so this
/// need not be cryptographic. The hex form is 32 digits.
pub struct Fnv([u64; 2]);

impl Fnv {
    pub fn start() -> Fnv {
        Fnv([0xcbf2_9ce4_8422_2325, 0x8422_2325_cbf2_9ce4])
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            for (i, s) in self.0.iter_mut().enumerate() {
                *s ^= u64::from(b) ^ (i as u64 * 0x9e);
                *s = s.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }

    pub fn hex(&self) -> String {
        format!("{:016x}{:016x}", self.0[0], self.0[1])
    }

    /// A named part: its name, then its tokens, each closed by a byte no token holds.
    pub fn part<'a>(&mut self, name: &str, tokens: impl IntoIterator<Item = &'a str>) {
        self.update(name.as_bytes());
        self.update(&[0]);
        for t in tokens {
            self.update(t.as_bytes());
            self.update(&[0xff]);
        }
        self.update(&[0xfe]);
    }
}

fn ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The end of a quoted literal that opens at `at` with `q`: past the closing quote (escapes
/// skipped), or the text's end.
fn quoted(c: &[char], at: usize, q: char) -> usize {
    let mut k = at + 1;
    while k < c.len() {
        if c[k] == '\\' {
            k += 2;
            continue;
        }
        if c[k] == q {
            return k + 1;
        }
        k += 1;
    }
    c.len()
}

/// Rust source as tokens: words (identifiers, keywords, number parts), literals whole (strings,
/// raw strings, chars), lifetimes, each of `()[]{};,`, and runs of other punctuation. Comments
/// and whitespace are dropped. Two texts with the same tokens compile alike; this is not a full
/// lexer, only one that never puts a comment's text into a token.
pub fn lex(text: &str) -> Vec<String> {
    lex_at(text).into_iter().map(|(t, _)| t).collect()
}

/// `lex`, each token with the number of characters before it.
fn lex_at(text: &str) -> Vec<(String, usize)> {
    let c: Vec<char> = text.chars().collect();
    let s = |a: usize, b: usize| c[a..b.min(c.len())].iter().collect::<String>();
    let mut out = vec![];
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            // Block comments nest.
            let mut depth = 0usize;
            while i < c.len() {
                if c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if ident_char(ch) {
            let at = i;
            while i < c.len() && ident_char(c[i]) {
                i += 1;
            }
            let word = s(at, i);
            let here = c.get(i).copied();
            if matches!(word.as_str(), "r" | "br" | "cr") && matches!(here, Some('"' | '#')) {
                let mut j = i;
                while c.get(j) == Some(&'#') {
                    j += 1;
                }
                let hashes = j - i;
                if c.get(j) == Some(&'"') {
                    let mut k = j + 1;
                    while k < c.len() && !(c[k] == '"' && (1..=hashes).all(|h| c.get(k + h) == Some(&'#'))) {
                        k += 1;
                    }
                    let end = (k + 1 + hashes).min(c.len());
                    out.push((s(at, end), at));
                    i = end;
                    continue;
                }
                // `r#ident`: the word, then `#` as punctuation.
            }
            if (matches!(word.as_str(), "b" | "c") && here == Some('"')) || (word == "b" && here == Some('\'')) {
                let end = quoted(&c, i, here.unwrap_or('"'));
                out.push((s(at, end), at));
                i = end;
                continue;
            }
            out.push((word, at));
        } else if ch == '"' {
            let end = quoted(&c, i, '"');
            out.push((s(i, end), i));
            i = end;
        } else if ch == '\'' {
            let end = if next == Some('\\') {
                quoted(&c, i, '\'')
            } else if c.get(i + 2) == Some(&'\'') {
                i + 3
            } else {
                // A lifetime or a label.
                let mut k = i + 1;
                while k < c.len() && ident_char(c[k]) {
                    k += 1;
                }
                k
            };
            out.push((s(i, end), i));
            i = end;
        } else if "()[]{};,".contains(ch) {
            out.push((ch.to_string(), i));
            i += 1;
        } else {
            let at = i;
            while i < c.len()
                && c[i].is_ascii_punctuation()
                && !"()[]{};,\"'_".contains(c[i])
                && !(c[i] == '/' && matches!(c.get(i + 1), Some('/' | '*')))
            {
                i += 1;
            }
            if i == at {
                i += 1;
            }
            out.push((s(at, i), at));
        }
    }
    out
}

/// If the tokens at `at` are `#[cfg(test)]` or `#[cfg(all(.., test, ..))]`: the index after the `]`.
fn test_cfg(t: &[String], at: usize) -> Option<usize> {
    let is = |k: usize, w: &str| t.get(k).is_some_and(|x| x == w);
    if !(is(at, "#") && is(at + 1, "[") && is(at + 2, "cfg") && is(at + 3, "(")) {
        return None;
    }
    if is(at + 4, "test") && is(at + 5, ")") && is(at + 6, "]") {
        return Some(at + 7);
    }
    if !(is(at + 4, "all") && is(at + 5, "(")) {
        return None;
    }
    // The arguments of all(..): one of them is the bare word `test`.
    let (mut k, mut depth, mut arg_start, mut found) = (at + 6, 0usize, at + 6, false);
    loop {
        let x = t.get(k)?.as_str();
        match x {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" if depth > 0 => depth -= 1,
            ")" | "," if depth == 0 => {
                found |= k == arg_start + 1 && t[arg_start] == "test";
                arg_start = k + 1;
                if x == ")" {
                    break;
                }
            }
            _ => {}
        }
        k += 1;
    }
    (found && is(k + 1, ")") && is(k + 2, "]")).then_some(k + 3)
}

/// The end of the item (or field, statement, arm) starting at `at`, after its outer attributes:
/// past a `;` or `,` at its own level, or past the `}` that closes a block it opened at its own
/// level, or at a closing bracket of the enclosing level (not taken). Ends early rather than
/// late: what is not skipped is hashed, which costs only a cache miss.
fn item_end(t: &[String], mut at: usize) -> usize {
    while t.get(at).is_some_and(|x| x == "#") && t.get(at + 1).is_some_and(|x| x == "[") {
        let mut depth = 0usize;
        at += 1;
        while at < t.len() {
            match t[at].as_str() {
                "[" | "(" | "{" => depth += 1,
                "]" | ")" | "}" => {
                    depth -= 1;
                    if depth == 0 {
                        at += 1;
                        break;
                    }
                }
                _ => {}
            }
            at += 1;
        }
    }
    let mut depth = 0usize;
    while at < t.len() {
        match t[at].as_str() {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                if depth == 0 {
                    return at;
                }
                depth -= 1;
                if depth == 0 && t[at] == "}" {
                    return at + 1;
                }
            }
            ";" | "," if depth == 0 => return at + 1,
            _ => {}
        }
        at += 1;
    }
    at
}

/// The tokens of `text` without its test-only items, and the names of the modules it declares
/// test-only in files of their own (`#[cfg(test)] mod name;`).
pub fn strip(text: &str) -> (Vec<String>, Vec<String>) {
    let (kept, test_mods, _) = strip_spans(&lex(text));
    (kept, test_mods)
}

/// `strip` over tokens, and the ranges of tokens it left out.
fn strip_spans(t: &[String]) -> (Vec<String>, Vec<String>, Vec<std::ops::Range<usize>>) {
    let (mut kept, mut test_mods, mut spans) = (vec![], vec![], vec![]);
    let mut i = 0;
    while i < t.len() {
        if let Some(after) = test_cfg(t, i) {
            let end = item_end(t, after);
            spans.push(i..end);
            let item: Vec<&str> = t[after..end].iter().map(String::as_str).collect();
            // `.. mod name ;` (after any further attributes, `pub`): its file is a test file.
            if let [.., "mod", name, ";"] = item.as_slice() {
                test_mods.push((*name).to_owned());
            }
            i = end;
        } else {
            kept.push(t[i].clone());
            i += 1;
        }
    }
    (kept, test_mods, spans)
}

/// What `strip` leaves out of `text`: each span's first and last line and its last tokens, for a
/// reader who checks that no code the translator runs is in one.
pub fn left_out(text: &str) -> Vec<(usize, usize, String)> {
    let at = lex_at(text);
    let t: Vec<String> = at.iter().map(|(t, _)| t.clone()).collect();
    let line = |token: usize| 1 + text.chars().take(at[token].1).filter(|&c| c == '\n').count();
    strip_spans(&t).2.into_iter().map(|r| (line(r.start), line(r.end - 1), t[r.start.max(r.end.saturating_sub(3))..r.end].join(" "))).collect()
}

/// Every `.rs` file under `dir`.
pub fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Where the modules declared in `file` live: beside it for `lib.rs`, `main.rs` and `mod.rs`,
/// else in the folder named after it.
fn module_dir(file: &Path) -> PathBuf {
    let parent = file.parent().unwrap_or(Path::new("")).to_path_buf();
    match file.file_name().and_then(|n| n.to_str()) {
        Some("lib.rs" | "main.rs" | "mod.rs") => parent,
        _ => parent.join(file.file_stem().unwrap_or_default()),
    }
}

/// Every `.rs` file under `src` in its token form, with its path relative to `src`, in path
/// order; files of test-only modules are left out. The texts are given by `read`.
pub fn tree(src: &Path, read: impl Fn(&Path) -> String) -> Vec<(String, Vec<String>)> {
    let mut files = vec![];
    rs_files(src, &mut files);
    of_files(src, files, read)
}

/// `tree` over the files given. A test-only module's file is left out only if its name says so too
/// (`*_tests.rs`): `#[cfg(test)] mod x;` alone does not tell which file that is (it may stand in an
/// inline module, have a `#[path]`, or pair with a `#[cfg(not(test))] mod x;`), and a file too many
/// in the key costs a cache miss, a file too few hides a change.
fn of_files(src: &Path, mut files: Vec<PathBuf>, read: impl Fn(&Path) -> String) -> Vec<(String, Vec<String>)> {
    files.sort();
    let mut stripped = vec![];
    let mut excluded: Vec<PathBuf> = vec![];
    for f in &files {
        let (tokens, test_mods) = strip(&read(f));
        let dir = module_dir(f);
        for m in test_mods.iter().filter(|m| m.ends_with("_tests")) {
            excluded.push(dir.join(format!("{m}.rs")));
            excluded.push(dir.join(m));
        }
        stripped.push((f, tokens));
    }
    stripped
        .into_iter()
        .filter(|(f, _)| !excluded.iter().any(|x| f.starts_with(x)))
        .map(|(f, tokens)| (f.strip_prefix(src).unwrap_or(f).to_string_lossy().replace('\\', "/"), tokens))
        .collect()
}

/// Every `VICTORY_*` switch in `tree`: the string literals (raw ones too) that are such a name.
pub fn switches(tree: &[(String, Vec<String>)]) -> std::collections::BTreeSet<String> {
    let name = |t: &str| {
        let s = t.split_once('"')?.1.trim_end_matches('#').strip_suffix('"')?;
        let rest = s.strip_prefix("VICTORY_")?;
        (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')).then(|| s.to_owned())
    };
    tree.iter().flat_map(|(_, tokens)| tokens).filter_map(|t| name(t)).collect()
}

/// The functions `names` of `text` in token form, each from its name to the end of its block. A
/// name that is not there once (test code aside) stops the build: renamed or moved, it would
/// leave the key in silence.
pub fn functions(text: &str, names: &[&str]) -> Vec<String> {
    let t = strip(text).0;
    let mut out = vec![];
    for name in names {
        let at: Vec<usize> = (1..t.len()).filter(|&i| t[i] == *name && t[i - 1] == "fn").collect();
        assert_eq!(at.len(), 1, "`fn {name}` is there {} times, not once: it is part of the shader cache's key", at.len());
        // `round`: brackets open before the body, where a block can stand (`[u8; const { 4 }]`).
        let (mut depth, mut round) = (0usize, 0usize);
        for x in &t[at[0]..] {
            out.push(x.clone());
            match x.as_str() {
                "(" | "[" if depth == 0 => round += 1,
                ")" | "]" if depth == 0 => round -= 1,
                _ if round > 0 => {}
                "{" => depth += 1,
                "}" if depth == 1 => break,
                "}" => depth -= 1,
                _ => {}
            }
        }
    }
    out
}

/// victory-shader's word of the key: its tree in token form and its manifest (which features are
/// on by default, and those of the crates it uses: no lock file says that).
pub fn crate_hash(tree: &[(String, Vec<String>)], manifest: &str) -> String {
    let mut h = Fnv::start();
    for (rel, tokens) in tree {
        h.part(rel, tokens.iter().map(String::as_str));
    }
    h.part("Cargo.toml", [manifest]);
    h.hex()
}

/// translate-dir's word of the key: its source in token form, its manifest and its lock file.
pub fn tool_hash(main: &str, manifest: &str, lock: &str) -> String {
    let mut h = Fnv::start();
    h.part("main.rs", strip(main).0.iter().map(String::as_str));
    h.part("Cargo.toml", [manifest]);
    h.part("Cargo.lock", [lock]);
    h.hex()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> String {
        let mut h = Fnv::start();
        h.part("a.rs", strip(text).0.iter().map(String::as_str));
        h.hex()
    }

    const BASE: &str = "fn f(x: u32) -> u32 {\n    x + 1\n}\n";

    #[test]
    fn comments_and_layout_keep_the_key() {
        let k = key(BASE);
        for same in [
            "// a comment\nfn f(x: u32) -> u32 {\n    x + 1 // why\n}\n",
            "/// doc\nfn f(x: u32)\n-> u32 { x\n+ 1 }",
            "fn f(x: u32) -> u32 { /* a /* nested */ block */ x + 1 }",
            "//! module doc\n/** outer doc */ fn f(x: u32) -> u32 { x + 1 }",
        ] {
            assert_eq!(key(same), k, "{same}");
        }
    }

    #[test]
    fn a_code_change_moves_the_key() {
        let k = key(BASE);
        for other in [
            "fn f(x: u32) -> u32 { x + 2 }",
            "fn f(x: u32) -> u32 { x - 1 }",
            "fn f(x: u64) -> u32 { x + 1 }",
            "fn f(x: u32) -> u32 { x+1; }",
            "fn f(x: u32) -> u32 { xx + 1 }",
        ] {
            assert_ne!(key(other), k, "{other}");
        }
        // Whitespace that splits a word or an operator is code.
        assert_ne!(key("fn f() -> bool { a && b }"), key("fn f() -> bool { a & &b }"));
        assert_ne!(key("fn f() { ab }"), key("fn f() { a b }"));
    }

    #[test]
    fn comment_marks_inside_literals_are_code() {
        // A literal's text is code: `//` and `/*` in it start no comment, and a change in it moves
        // the key.
        let s = r#"fn f() -> &'static str { "a // b /* c" }"#;
        assert_eq!(lex(s).iter().filter(|t| t.starts_with('"')).collect::<Vec<_>>(), ["\"a // b /* c\""]);
        assert_ne!(key(s), key(r#"fn f() -> &'static str { "a // b /* d" }"#));
        let raw = "fn f() -> &'static str { r##\"x \"# // y\"## }";
        assert_eq!(lex(raw)[lex(raw).len() - 2], "r##\"x \"# // y\"##");
        assert_ne!(key(raw), key("fn f() -> &'static str { r##\"x \"# // z\"## }"));
        // Chars, escapes, lifetimes, byte and C strings; a raw string has no escapes.
        assert_eq!(lex("'a' '\\'' b'/' 'x: loop {}"), ["'a'", "'\\''", "b'/'", "'x", ":", "loop", "{", "}"]);
        assert_eq!(lex(r#"b"a\"/*" c"//" r"a\" x"#), [r#"b"a\"/*""#, r#"c"//""#, r#"r"a\""#, "x"]);
    }

    #[test]
    fn test_only_code_keeps_the_key() {
        let k = key(BASE);
        let with_tests = format!("{BASE}#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{ assert_eq!(super::f(1), 2); }}\n}}\n");
        let changed = with_tests.replace("f(1), 2", "f(2), 3");
        assert_eq!(key(&with_tests), k);
        assert_eq!(key(&changed), k);
        assert_eq!(key(&format!("#[cfg(all(test, windows))]\nmod w {{ fn g() {{}} }}\n{BASE}")), k);
        assert_eq!(key(&format!("#[cfg(test)]\nconst N: [u8; 2] = [1, 2];\n{BASE}")), k);
        assert_eq!(key(&format!("#[cfg(test)]\n#[allow(unused)]\nuse std::fs;\n{BASE}")), k);
        // Not test-only: kept.
        for kept in [
            "#[cfg(not(test))]\nfn g() {}\n",
            "#[cfg(any(test, feature = \"host\"))]\nfn g() {}\n",
            "#[cfg(all(windows, any(test, feature = \"host\")))]\nfn g() {}\n",
            "#[cfg(all(testing))]\nfn g() {}\n",
        ] {
            assert_ne!(key(&format!("{kept}{BASE}")), k, "{kept}");
        }
    }

    #[test]
    fn a_test_attribute_skips_no_more_than_its_item() {
        // A field, a statement and an arm end at their own `,`, `;` or block.
        let (t, _) = strip("struct S { #[cfg(test)] a: u8, b: u16 }");
        assert_eq!(t.join(" "), "struct S { b : u16 }");
        let (t, _) = strip("fn f() { #[cfg(test)] g(); h(); }");
        assert_eq!(t.join(" "), "fn f ( ) { h ( ) ; }");
        let (t, _) = strip("fn f() { #[cfg(test)] { g() } h() }");
        assert_eq!(t.join(" "), "fn f ( ) { h ( ) }");
        // The last item of a block: the block's `}` stays.
        let (t, _) = strip("mod m { #[cfg(test)] fn g() {} }");
        assert_eq!(t.join(" "), "mod m { }");
    }

    #[test]
    fn test_module_files_are_left_out() {
        let (_, mods) = strip("mod a;\n#[cfg(test)]\nmod a_tests;\n#[cfg(all(test, windows))]\npub(crate) mod b_tests;\n#[cfg(test)]\nmod inline { }\n");
        assert_eq!(mods, ["a_tests", "b_tests"]);
        let text = |p: &Path| match p.to_str().unwrap() {
            "/src/lib.rs" => "mod emit;".to_owned(),
            "/src/emit/mod.rs" => "#[cfg(test)]\nmod x_tests;\nmod y;".to_owned(),
            _ => "fn f() {}".to_owned(),
        };
        let files = ["/src/lib.rs", "/src/emit/mod.rs", "/src/emit/x_tests.rs", "/src/emit/x_tests/deep.rs", "/src/emit/y.rs", "/src/emit/x_tests_not.rs"].map(PathBuf::from);
        let kept: Vec<String> = of_files(Path::new("/src"), files.to_vec(), text).into_iter().map(|(rel, _)| rel).collect();
        assert_eq!(kept, ["emit/mod.rs", "emit/x_tests_not.rs", "emit/y.rs", "lib.rs"]);
        assert_eq!(module_dir(Path::new("/src/emit/y.rs")), Path::new("/src/emit/y"));
    }

    #[test]
    fn a_compiled_file_is_not_left_out_for_a_test_module_of_its_name() {
        for root in [
            "mod foo;\nmod inner {\n    #[cfg(test)]\n    mod foo;\n}\n",
            "#[cfg(not(test))]\nmod foo;\n#[cfg(test)]\n#[path = \"stub.rs\"]\nmod foo;\n",
            "#[cfg(not(test))]\nmod foo;\n#[cfg(test)]\npub mod foo;\n",
        ] {
            let text = |p: &Path| if p.ends_with("lib.rs") { root.to_owned() } else { "fn f() {}".to_owned() };
            let files = ["/src/lib.rs", "/src/foo.rs", "/src/foo/deep.rs"].map(PathBuf::from);
            let kept: Vec<String> = of_files(Path::new("/src"), files.to_vec(), text).into_iter().map(|(rel, _)| rel).collect();
            assert_eq!(kept, ["foo/deep.rs", "foo.rs", "lib.rs"], "{root}");
        }
    }

    #[test]
    fn switches_are_the_literals_that_name_one() {
        // `V_` stands for the switches' prefix: the toggle policy (vkback's tests/policy.rs) takes
        // whole names in any file for switches somebody reads.
        let text = r##"fn f() { g("V_A"); g(r"V_B2"); g(r#"V_C"#); g("V_"); g("V_D is on"); g("XV_E"); } // "V_F"
#[cfg(test)]
mod tests { const T: &str = "V_G"; }"##;
        let found = switches(&[("a.rs".to_owned(), strip(&text.replace("V_", "VICTORY_")).0)]);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), ["A", "B2", "C"].map(|n| format!("VICTORY_{n}")));
    }

    #[test]
    fn named_functions_are_taken_whole() {
        let text = "fn a() -> Result<(u32, Vec<u8>), [u8; 2]> { if x { y() } z(1, 2) }\nfn b() { a() }\n#[cfg(test)]\nmod t { fn a() {} }\n";
        assert_eq!(functions(text, &["a"]).join(" "), "a ( ) -> Result < ( u32 , Vec < u8 > ) , [ u8 ; 2 ] > { if x { y ( ) } z ( 1 , 2 ) }");
        assert_eq!(functions(text, &["b"]).join(" "), "b ( ) { a ( ) }");
        assert_ne!(functions(text, &["a"]), functions(&text.replace("z(1, 2)", "z(1, 3)"), &["a"]));
        assert_eq!(functions(text, &["a"]), functions(&text.replace("b() { a() }", "b() { c() }"), &["a"]));
        assert_eq!(functions("fn a(x: [u8; const { 4 }]) { b }", &["a"]).join(" "), "a ( x : [ u8 ; const { 4 } ] ) { b }");
        assert!(std::panic::catch_unwind(|| functions("fn a() {}", &["gone"])).is_err());
    }

    #[test]
    fn the_list_of_what_is_left_out_has_its_lines() {
        let text = "fn f() {}\n// why\n#[cfg(test)]\nmod t {\n    fn g() { h(); }\n}\nfn i() {}\n#[cfg(test)]\nmod u;\n";
        assert_eq!(left_out(text), [(3, 6, "; } }".to_owned()), (8, 9, "mod u ;".to_owned())]);
        assert!(left_out("fn f() {}").is_empty());
    }

    #[test]
    fn each_part_of_the_tool_moves_its_word() {
        let (main, toml, lock) = ("fn main() { f(); }", "[features]\na = []\n", "name = \"x\"\nversion = \"1.0.0\"\n");
        let k = tool_hash(main, toml, lock);
        assert_eq!(tool_hash("// a comment\nfn main() {\n    f();\n}\n#[cfg(test)]\nmod tests {}\n", toml, lock), k);
        assert_ne!(tool_hash("fn main() { g(); }", toml, lock), k);
        assert_ne!(tool_hash(main, "[features]\nb = []\n", lock), k);
        assert_ne!(tool_hash(main, toml, "name = \"x\"\nversion = \"1.0.1\"\n"), k);
    }
}
