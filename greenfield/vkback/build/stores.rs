//! Read by build.rs and by the test that checks it (src/shader/key_tests.rs).

/// What vkback itself decides about a stored translation: what it tells translate-dir, rect-gs and
/// dxil-probe, what it takes from their answers, what it adds to the description, and the row it
/// makes of that. The functions' token form is a word of the translator key
/// (`shader::cache_folder`), so a change here starts a new database. Until 2026-12-14
/// translate-dir's bytes were in the key, which moved at nearly every build and hid it.
///
/// Around them stays out: which shaders are translated, in how many threads, and how many rows a
/// transaction takes (`Tools::prepare`, `Tools::obtain`).
pub const STORES: [(&str, &[&str]); 3] = [
    ("src/shader.rs", &["from_probe", "from_meta", "keep_in_meta", "push_base_of", "has_inputs", "args", "probe_args", "interface"]),
    ("src/shader/tools.rs", &["run_translate_dir", "translate_one", "make_in", "entry_from", "probe_one", "into_row", "dxil", "rect_make"]),
    ("src/fmt.rs", &["input_signature"]),
];
