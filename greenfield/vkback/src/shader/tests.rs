use super::*;
use crate::shaderdb::{self, Db, Kind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

pub(super) const HOST: Host = Host { lanes: 64, rdna: true, min_lanes: 32, denorm: [true; 2] };
const PROBE_BINDINGS: &str = "[ \"$1\" = --resource-bindings ] || exit 2\necho '0 0 0 1 1 1 1 1'";

/// A folder of its own under the system's temporary folder.
pub(super) fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vkback-shader-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// An executable shell script standing in for a tool.
pub(super) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// `f` again while the kernel says a script just written is still open for writing (another
/// test's fork inherited the descriptor for a moment).
pub(super) fn settled<T>(mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    for _ in 0..50 {
        match f() {
            Err(e) if e.contains("Text file busy") => std::thread::sleep(std::time::Duration::from_millis(20)),
            r => return r,
        }
    }
    f()
}

/// Audit A24: the cache's name follows what the translator itself says a translation depends on
/// (`translate-dir --fingerprint`), not a list of switches kept here.
#[test]
fn the_cache_folder_follows_the_translators_fingerprint() {
    let d = scratch("folder");
    // Says what the file beside it holds: the tool's bytes stay the same while its answer changes,
    // as translate-dir's does when a switch is set in the environment.
    let tool = script(&d, "translate-dir", "[ \"$1\" = --fingerprint ] || exit 2\n[ \"$2\" = --host ] || exit 2\ncat \"$0.says\"\necho \"$3\" | tr -d ,");
    let probe = script(&d, "dxil-probe", PROBE_BINDINGS);
    let says = d.join("translate-dir.says");
    // Two words: victory-shader's fingerprint, translate-dir's own (the host follows in the script).
    std::fs::write(&says, "00aa 11").unwrap();
    let (a, _) = settled(|| cache_folder(&tool, &probe, HOST)).unwrap();
    assert!(a.starts_with("tr-") && a.len() == 3 + 16, "{a}");
    assert_eq!(settled(|| cache_folder(&tool, &probe, HOST)).unwrap().0, a, "one answer, one name");
    std::fs::write(&says, "00ab 11").unwrap();
    let (b, build_b) = settled(|| cache_folder(&tool, &probe, HOST)).unwrap();
    assert_ne!(a, b, "another fingerprint, the same name");
    std::fs::write(&says, "00ab 12").unwrap();
    assert_ne!(settled(|| cache_folder(&tool, &probe, HOST)).unwrap().0, b, "another translate-dir source, the same name");
    std::fs::write(&says, "00ab 11").unwrap();
    // translate-dir rebuilt with nothing changed in what it says (its source, lock file and
    // switches): the same name, so the cache is kept; its build for the log differs.
    let rebuilt = script(&d, "translate-dir-2", "[ \"$1\" = --fingerprint ] || exit 2\n[ \"$2\" = --host ] || exit 2\ncat \"$0.says\"\necho \"$3\" | tr -d , # rebuilt");
    std::fs::copy(&says, d.join("translate-dir-2.says")).unwrap();
    let (c, build_c) = settled(|| cache_folder(&rebuilt, &probe, HOST)).unwrap();
    assert_eq!(c, b, "a rebuild that says the same keeps the name");
    assert_ne!(build_c, build_b);
    // The translator is told the device, and writes other shaders for another one.
    assert_ne!(settled(|| cache_folder(&tool, &probe, Host { lanes: 32, rdna: false, ..HOST })).unwrap().0, b);
    // So is dxil-probe.
    assert_ne!(settled(|| cache_folder(&tool, &probe, Host { denorm: [true, false], ..HOST })).unwrap().0, b);
    // Another build of dxil-probe, still keyed by its bytes: another name.
    let probe2 = script(&d, "dxil-probe-2", &format!("{PROBE_BINDINGS}\n# rebuilt"));
    assert_ne!(settled(|| cache_folder(&tool, &probe2, HOST)).unwrap().0, b);
    // And so another database file (audit A24: the fingerprint keys everything).
    assert_ne!(shaderdb::tr_path(&d, &a), shaderdb::tr_path(&d, &b));
    let _ = std::fs::remove_dir_all(&d);
}

const META: &str = r#"{"stage":"VS","user_data":[[8,0,2,0],[9,1,2,0]],"user_dwords":16,"root_cbvs":[],"root_srvs":[255,3],"root_uavs":[],"static_samplers":0,"samplers":[]}"#;
const HASH: &str = "00aa11bb22cc33dd44ee55ff66778899";

/// Stand-ins for translate-dir and dxil-probe in a new folder: translate-dir's path, the probe's.
/// The probe fails while `<dir>/probe-fails` exists; each translate-dir run adds a line to
/// `<dir>/runs`.
fn fake_tools(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let d = scratch(name);
    let translate_dir = script(&d, "translate-dir", &format!(
        "echo run >> \"$(dirname \"$0\")/runs\"\nfor f in \"$1\"/*.bin; do n=$(basename \"$f\" .bin); h=${{n#*-}}; mkdir -p \"$2/VS\"; echo dxil > \"$2/VS/$h.dxil\"; echo '{META}' > \"$2/VS/$h.meta.json\"; done"));
    let probe = script(&d, "dxil-probe", concat!(
        "[ -e \"$(dirname \"$0\")/probe-fails\" ] && { echo '{\"status\":\"error\"}'; exit 0; }\n",
        "printf '\\003\\002\\043\\007\\000\\000\\001\\000\\000\\000\\000\\000\\010\\000\\000\\000\\000\\000\\000\\000' > \"$2\"\n",
        "echo '{\"status\":\"ok\",\"wave\":[0,0,0],\"hwave\":[0,0]}'"));
    (d, translate_dir, probe)
}

/// Offline tools over a folder with one container (`vertex-<HASH>.bin`).
fn offline(name: &str) -> (PathBuf, Tools) {
    let (d, translate_dir, probe) = fake_tools(name);
    std::fs::create_dir_all(d.join("containers")).unwrap();
    std::fs::write(d.join("containers").join(format!("vertex-{HASH}.bin")), b"container").unwrap();
    let tools = Tools::offline(Containers::Dir(d.join("containers")), d.join("db").join("tr-test.sqlite"), translate_dir, probe, HOST);
    (d, tools)
}

/// The same files and database as `t`, nothing in memory: what another run starts with.
fn again(t: &Tools) -> Tools {
    Tools::offline(t.containers.clone(), t.db.clone(), t.programs.translate_dir.clone(), t.programs.probe.clone(), t.programs.host)
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn runs(d: &Path) -> usize {
    std::fs::read_to_string(d.join("runs")).unwrap_or_default().lines().count()
}

fn rows(t: &Tools) -> (u64, u64) {
    let db = Db::open(&t.db, Kind::Translations).unwrap();
    (db.count("shaders").unwrap(), db.count("dxil").unwrap())
}

/// One container under two stages: the batch makes both rows, each with its stage's push base. The
/// DXIL table has no stage (`shaderdb`): it keeps one of the two, whichever was written first.
#[test]
fn the_batch_keeps_two_stages_of_one_hash_apart() {
    let (d, tools) = offline("stages");
    std::fs::write(d.join("containers").join(format!("pixel-{HASH}.bin")), b"container").unwrap();
    let wanted = ["vertex", "pixel"].map(|stage| (stage.to_string(), HASH.to_string()));
    assert_eq!(settled(|| Ok(tools.prepare(&wanted))).unwrap(), 2);
    assert!(wanted.iter().all(|(stage, hash)| tools.usable(stage, hash)));
    assert_eq!(rows(&tools), (2, 1));
    assert_eq!(files(&tools.scratch), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);
}

/// A translation is one row (and its DXIL's); no file stays, in the scratch folder or elsewhere.
/// A later run reads the row instead of translating.
#[test]
fn a_translation_is_a_row_and_leaves_no_file() {
    let (d, tools) = offline("row");
    let t = settled(|| tools.translate("vertex", HASH)).unwrap();
    assert_eq!((t.spirv.len(), t.spirv[0], t.user_words.len(), t.user_dwords), (5, SPIRV_MAGIC, 2, 16));
    assert_eq!(t.roots, [('s', 255), ('s', 3)]);
    // The container is not DXBC: an empty signature, but known (the renderer reads no container).
    assert_eq!(t.inputs, Some(vec![]));
    assert_eq!(rows(&tools), (1, 1));
    assert_eq!(files(&tools.scratch), Vec::<String>::new());
    assert!(files(&d.join("db")).iter().all(|f| f.starts_with("tr-test.sqlite") || f == "tmp"), "{:?}", files(&d.join("db")));
    assert!(tools.usable("vertex", HASH) && tools.ready("vertex", HASH).is_some());
    assert_eq!(runs(&d), 1);
    // Another run: from the database, no tool runs, and the interface is the same.
    let later = again(&tools);
    assert!(later.ready("vertex", HASH).is_none(), "nothing in memory before the database is read");
    let t2 = later.translate("vertex", HASH).unwrap();
    assert_eq!((t2.spirv, t2.user_dwords, t2.inputs, later.mem.looked_up.load(Relaxed), later.mem.made.load(Relaxed)), (t.spirv, 16, Some(vec![]), 1, 0));
    assert_eq!(runs(&d), 1);
    // And with the start read, memory answers without a lookup (the renderer's path).
    let warm = again(&tools);
    assert_eq!(warm.preload().unwrap(), 1);
    assert!(warm.ready("vertex", HASH).is_some());
    assert_eq!(warm.mem.looked_up.load(Relaxed), 0);
    // A probe that fails leaves no row.
    let none = "ffaa11bb22cc33dd44ee55ff66778899";
    std::fs::write(d.join("containers").join(format!("vertex-{none}.bin")), b"other").unwrap();
    std::fs::write(d.join("probe-fails"), b"").unwrap();
    assert!(settled(|| tools.translate("vertex", none)).unwrap_err().contains("dxil-spirv"));
    assert_eq!(rows(&tools), (1, 1));
    assert!(!tools.usable("vertex", none) && tools.ready("vertex", none).is_none());
    assert_eq!(files(&tools.scratch), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&d);
}

/// Audit A25: an entry of another shape, or cut, is made again and counted; it failed its shader
/// for good while entries were files (and `unwrap`s panicked the thread).
#[test]
fn an_unusable_entry_is_made_again_and_counted() {
    let (d, tools) = offline("remade");
    settled(|| tools.translate("vertex", HASH)).unwrap();
    let whole: Vec<u8> = [SPIRV_MAGIC, 0x10000, 0, 8, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    let count = || CACHE_REMADE.load(Relaxed);
    let put = |meta: &[u8], spirv: &[u8]| {
        let mut db = Db::open(&tools.db, Kind::Translations).unwrap();
        db.write(&[Write::ForgetShader { hash: HASH.into(), base: 0 }, Write::Shader { hash: HASH.into(), base: 0, meta: meta.to_vec(), spirv: Arc::new(spirv.to_vec()), dxil: None }]).unwrap();
    };
    let bad: [(&[u8], &[u8]); 6] = [
        (b"", &whole),                               // no meta
        (&META.as_bytes()[..40], &whole),            // cut
        (b"null", &whole),                           // JSON of another shape
        (br#"{"user_data":[["x",0,0,0]]}"#, &whole), // rows that are not numbers
        (META.as_bytes(), &whole[..7]),              // a cut word
        (META.as_bytes(), b""),                      // no SPIR-V
    ];
    for (i, (meta, spirv)) in bad.iter().enumerate() {
        put(meta, spirv);
        let before = (count(), runs(&d));
        // A run that finds it: the lookup (the job a renderer's question starts) makes it again.
        let t = again(&tools);
        let got = settled(|| t.obtain("vertex", HASH)).unwrap_or_else(|e| panic!("case {i}: {e}"));
        assert_eq!(got.user_words.len(), 2, "case {i}");
        assert!(count() > before.0, "case {i}: not counted");
        assert_eq!(runs(&d), before.1 + 1, "case {i}: not translated again");
        assert_eq!(t.code("vertex", HASH).unwrap(), [SPIRV_MAGIC, 0x10000, 0, 8, 0], "case {i}");
        assert_eq!(rows(&tools).0, 1, "case {i}");
        // The start read leaves such a row out of memory, so the renderer asks for it.
        put(meta, spirv);
        let t = again(&tools);
        t.preload().unwrap();
        assert!(t.ready("vertex", HASH).is_none(), "case {i}");
        // And the warm step goes by `usable`: made again there.
        let before = count();
        assert_eq!(settled(|| Ok(t.prepare(&[("vertex".to_string(), HASH.to_string())]))).unwrap(), 1, "case {i}");
        assert!(count() > before && t.usable("vertex", HASH), "case {i}");
        assert_eq!(t.prepare(&[("vertex".to_string(), HASH.to_string())]), 0, "a usable entry is left alone");
    }
    assert!(cache_remade_report().contains("first: "));
    // Whole words that are not SPIR-V: the lookup reads no SPIR-V (`shaderdb::Interface`), so it
    // passes there and at the start read; the maker's read finds it, the row goes, and the next
    // need makes it again.
    // (The meta as a vertex shader's row has it, with its signature: else memory leaves the row
    // to a lookup, which reads the container for it.)
    put(&checked_meta(META.as_bytes(), &whole, Some(b"container")).unwrap(), &[0u8; 20]);
    let t = again(&tools);
    t.preload().unwrap();
    let before = count();
    assert!(t.ready("vertex", HASH).is_some() && t.usable("vertex", HASH));
    assert_eq!(count(), before);
    assert!(t.code("vertex", HASH).unwrap_err().contains("removed"));
    assert!(count() > before && t.ready("vertex", HASH).is_none() && rows(&tools).0 == 0);
    assert_eq!(settled(|| t.translate("vertex", HASH)).unwrap().spirv[0], SPIRV_MAGIC);
    // When it cannot be made again, the error says both things.
    put(b"{", &whole);
    std::fs::write(d.join("probe-fails"), b"").unwrap();
    let e = again(&tools).translate("vertex", HASH).unwrap_err();
    assert!(e.contains("cache entry unusable") && e.contains("dxil-spirv"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Live: the title's container and the translation are in memory at once and reach the databases
/// through the writer thread; the caller's thread writes nothing, and what was written leaves
/// memory.
#[test]
fn a_live_run_keeps_in_memory_what_is_not_written_yet() {
    let (d, translate_dir, probe) = fake_tools("live");
    let source = d.join("store").join(shaderdb::SOURCE_FILE);
    let db = d.join("store").join("db").join("tr-test.sqlite");
    let tools = Tools::live(Some(source.clone()), db.clone(), translate_dir.clone(), probe.clone(), HOST);
    assert!(!tools.container_written("vertex", HASH), "not known before the title creates it");
    // The container thread's part (`shaderstore::write_created`).
    crate::shaderstore::write_created(&tools, true, vec![("vertex".into(), b"container".to_vec())], Some(([7; 16], b"state".to_vec())));
    let hash = crate::shaderstore::hex(&crate::shaderstore::hash16(b"container"));
    assert!(tools.container_written("vertex", &hash));
    // A translation job's part: the container from memory, the result in memory and to the writer.
    let t = settled(|| tools.obtain("vertex", &hash)).unwrap();
    assert_eq!((t.user_dwords, tools.mem.made.load(Relaxed)), (16, 1));
    assert!(tools.ready("vertex", &hash).is_some());
    assert_eq!(tools.code("vertex", &hash).unwrap()[0], SPIRV_MAGIC);
    let writer = tools.writer.as_ref().unwrap();
    assert!(writer.flush(std::time::Duration::from_secs(20)));
    assert_eq!((writer.dropped.load(Relaxed), writer.failed.load(Relaxed)), (0, 0), "{}", writer.report());
    // Written: the copies are gone from memory, the maker reads the database now.
    assert!(tools.report().contains("not written yet 0 shaders, 0 containers"), "{}", tools.report());
    let from_db = tools.mem.code_db.load(Relaxed);
    assert_eq!(tools.code("vertex", &hash).unwrap()[0], SPIRV_MAGIC);
    assert_eq!(tools.mem.code_db.load(Relaxed), from_db + 1);
    let src = Db::open(&source, Kind::Source).unwrap();
    assert_eq!(src.container("vertex", &hash).unwrap().as_deref(), Some(&b"container"[..]));
    assert_eq!(src.state(&crate::shaderstore::hex(&[7; 16])).unwrap().as_deref(), Some(&b"state"[..]));
    // The same container again (the title creates the same shader many times): nothing new.
    let pushed = writer.pushed.load(Relaxed);
    crate::shaderstore::write_created(&tools, true, vec![("vertex".into(), b"container".to_vec())], Some(([7; 16], b"state".to_vec())));
    assert_eq!(writer.pushed.load(Relaxed), pushed);
    // The next run's start read: everything from the databases, no tool run.
    let before = runs(&d);
    let next = Tools::live(Some(source.clone()), db, translate_dir, probe, HOST);
    // A recorded pipeline (a compute one: no state) comes back with its warm-up key.
    let e = crate::shaderstore::Entry { shaders: vec![("vertex".into(), hash.clone())], state: None };
    tools.store(Write::Pipeline { key: e.key(), line: e.line() }).unwrap();
    // And a rectangle geometry stage an earlier run made is in memory after the start read.
    let gs: Vec<u8> = [SPIRV_MAGIC, 0x10000, 0, 8, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    tools.store(Write::RectGs { tool: tools.programs.rect_tool().into(), vs: hash.clone(), ps: "none".into(), spirv: Arc::new(gs) }).unwrap();
    assert!(next.rect_ready(&hash, None).is_none());
    assert!(writer.flush(std::time::Duration::from_secs(20)));
    let s = crate::shaderstore::read_start(&next, Some(&source), None);
    assert_eq!((s.interfaces, s.containers, s.pipes.len(), s.errors.len()), (1, 1, 1, 0), "{:?}", s.errors);
    assert_eq!(s.warm, [crate::warm::key_of([("vertex", hash.as_str())].into_iter(), None)]);
    assert_eq!(next.rect_ready(&hash, None).map(|c| c.len()), Some(5));
    assert!(next.container_written("vertex", &hash) && next.ready("vertex", &hash).is_some());
    assert_eq!(next.code("vertex", &hash).unwrap()[0], SPIRV_MAGIC);
    assert_eq!((runs(&d), next.mem.made.load(Relaxed)), (before, 0));
    let _ = std::fs::remove_dir_all(&d);
}

/// A run without a store (`VKB_SHADER_STORE=0`): containers stay in memory, translations go to
/// the run's own database.
#[test]
fn a_run_without_a_store_translates_from_memory() {
    let (d, translate_dir, probe) = fake_tools("nostore");
    let tools = Tools::live(None, d.join("run").join("tr-test.sqlite"), translate_dir, probe, HOST);
    crate::shaderstore::write_created(&tools, false, vec![("vertex".into(), b"container".to_vec())], None);
    let hash = crate::shaderstore::hex(&crate::shaderstore::hash16(b"container"));
    assert_eq!(settled(|| tools.obtain("vertex", &hash)).unwrap().user_dwords, 16);
    let writer = tools.writer.as_ref().unwrap();
    assert!(writer.flush(std::time::Duration::from_secs(20)));
    assert_eq!((writer.failed.load(Relaxed), rows(&tools).0), (0, 1), "{}", writer.report());
    assert!(tools.report().contains("not written yet 0 shaders, 1 containers"), "{}", tools.report());
    let _ = std::fs::remove_dir_all(&d);
}

/// The import's check of an entry kept as files: what the renderer would refuse is refused, and a
/// vertex shader's meta gets the signature a new translation has.
#[test]
fn an_imported_entry_is_checked_and_gets_its_signature() {
    let whole: Vec<u8> = [SPIRV_MAGIC, 0x10000, 0, 8, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
    assert_eq!(checked_meta(META.as_bytes(), &whole, None).unwrap(), META.as_bytes());
    let with = checked_meta(META.as_bytes(), &whole, Some(b"not DXBC")).unwrap();
    assert_eq!(parse("vertex", &with).unwrap().inputs, Some(vec![]));
    assert_eq!(parse("vertex", META.as_bytes()).unwrap().inputs, None);
    assert!(checked_meta(b"null", &whole, None).is_err());
    assert!(checked_meta(META.as_bytes(), &whole[..7], None).is_err());
}

#[test]
fn spirv_that_is_not_whole_words_is_an_error() {
    let mut b = vec![0x03, 0x02, 0x23, 0x07];
    b.extend([0u8; 16]);
    assert_eq!(spirv_words(&b).unwrap().len(), 5);
    assert!(spirv_words(&b[..19]).is_err());
    assert!(spirv_words(&b[..16]).is_err());
    b[0] = 0;
    assert!(spirv_words(&b).is_err());
    assert!(spirv_words(&[]).is_err());
}

#[test]
fn no_fingerprint_no_cache_folder() {
    let d = scratch("nokey");
    let probe = script(&d, "dxil-probe", PROBE_BINDINGS);
    // A translate-dir from before --fingerprint takes it for a folder and fails.
    let old = script(&d, "old", "echo 'thread main panicked' >&2\nexit 101");
    assert!(settled(|| cache_folder(&old, &probe, HOST)).unwrap_err().contains("--fingerprint"));
    let silent = script(&d, "silent", "exit 0");
    assert!(settled(|| cache_folder(&silent, &probe, HOST)).is_err());
    let words = script(&d, "words", "echo translated 0, failed 0");
    assert!(settled(|| cache_folder(&words, &probe, HOST)).is_err());
    assert!(cache_folder(&d.join("missing"), &probe, HOST).is_err());
    // One word: a translate-dir from before its own source joined the key.
    let one = script(&d, "one", "echo 1f");
    assert!(settled(|| cache_folder(&one, &probe, HOST)).unwrap_err().contains("two hex words"));
    let three = script(&d, "three", "echo 1f 2e 3d");
    assert!(settled(|| cache_folder(&three, &probe, HOST)).is_err());
    let ok = script(&d, "ok", "echo 1f 2e");
    assert!(settled(|| cache_folder(&ok, &probe, HOST)).is_ok());
    assert!(cache_folder(&ok, &d.join("missing"), HOST).is_err());
    let _ = std::fs::remove_dir_all(&d);
}

/// dxil-probe is a small wrapper around dxil-spirv's library, which is built apart from it: the same probe with
/// another library writes other SPIR-V, so it has another name. Real programs, since the system's loader says
/// which library is loaded.
#[test]
fn another_converter_library_is_another_cache_folder() {
    let d = scratch("converter");
    let cc = |args: &[&str]| {
        let o = Command::new("cc").current_dir(&d).args(args).output().unwrap();
        assert!(o.status.success(), "cc {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    let library = |folder: &str, answer: u32| {
        std::fs::create_dir_all(d.join(folder)).unwrap();
        std::fs::write(d.join("lib.c"), format!("int convert(void) {{ return {answer}; }}\n")).unwrap();
        let out = format!("{folder}/libdxil-spirv-c-shared.so.2");
        cc(&["-shared", "-fPIC", "-Wl,-soname,libdxil-spirv-c-shared.so.2", "lib.c", "-o", &out]);
        out
    };
    let tool = script(&d, "translate-dir", "echo 1f 2e");
    let first = library("a", 1);
    std::fs::write(d.join("probe.c"), "#include <stdio.h>\nint convert(void);\nint main(int n, char **a) { (void)a; puts(\"0 0 0 1 1 1 1 1\"); return n < 2 ? convert() : 0; }\n").unwrap();
    let run_path = format!("-Wl,-rpath,{}", d.join("a").display());
    cc(&["probe.c", &first, &run_path, "-o", "dxil-probe"]);
    let probe = d.join("dxil-probe");
    let bytes = std::fs::read(&probe).unwrap();
    let name = || settled(|| cache_folder(&tool, &probe, HOST));
    let (a, build_a) = name().unwrap();
    assert_eq!(name().unwrap().0, a, "one library, one name");

    // Beside the probe, as a library built again at another commit: the probe's bytes stay.
    library("a", 2);
    let (b, build_b) = name().unwrap();
    assert_eq!(std::fs::read(&probe).unwrap(), bytes);
    assert_ne!(b, a, "another library, the same name: its old translations would be used");
    assert_ne!(build_b, build_a);
    library("a", 1);
    assert_eq!(name().unwrap().0, a, "the first library again, its name again");

    // No library, no name: nothing says what would convert.
    std::fs::remove_file(d.join(&first)).unwrap();
    assert!(name().is_err());
    let why = converter(&probe).unwrap_err();
    assert!(why.contains("the loader does not say where"), "{why}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Each thing the name is made of moves it, and nothing moves from one part into the next.
#[test]
fn every_part_of_the_key_moves_the_name() {
    let (probe, library) = (vec![1, 2], vec![3]);
    let parts = [probe.clone(), library.clone()];
    let name = folder_name("1f 2e", "aa", &parts, HOST, None);
    let config = Some(std::ffi::OsStr::new("x"));
    let other = [
        folder_name("1f 2d", "aa", &parts, HOST, None),
        folder_name("1f 2e", "ab", &parts, HOST, None),
        folder_name("1f 2ea", "a", &parts, HOST, None),
        folder_name("1f 2e", "aa", &[probe.clone(), vec![4]], HOST, None),
        folder_name("1f 2e", "aa", &[probe], HOST, None),
        folder_name("1f 2e", "aa", &[vec![1], vec![2, 3]], HOST, None),
        folder_name("1f 2e", "aa", &parts, Host { denorm: [true, false], ..HOST }, None),
        folder_name("1f 2e", "aa", &parts, HOST, config),
        folder_name("1f 2e", "aa", &parts, HOST, Some(std::ffi::OsStr::new(""))),
    ];
    let mut all: Vec<&String> = other.iter().chain([&name]).collect();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 10, "two of them share a name");
    assert_eq!(folder_name("1f 2e", "aa", &parts, HOST, None), name);
}

#[test]
fn incompatible_probe_has_no_cache_folder() {
    let d = scratch("old-probe");
    let old = script(&d, "old-probe", "exit 2");
    let wrong = script(&d, "wrong-bindings", "echo '0 0 1 2 3 4 5 6'");
    let failed = script(&d, "failed-probe", &format!("{PROBE_BINDINGS}\nexit 2"));
    // The guard runs before the translator and before either caller can open a database.
    for probe in [&old, &wrong, &failed] {
        let err = settled(|| cache_folder(&d.join("missing-translator"), probe, HOST)).unwrap_err();
        assert!(err.contains("incompatible dxil-probe resource bindings"), "{err}");
        assert!(err.contains("set VKB_DXIL_PROBE"), "{err}");
        // The hint names no script that replaces the default probe other builds may still use.
        assert!(!err.contains("build-dxil-probe.sh"), "{err}");
        assert!(err.contains(probe.to_str().unwrap()), "{err}");
    }
    let _ = std::fs::remove_dir_all(&d);
}
