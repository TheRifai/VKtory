//! The shader store's tests.
use super::*;

#[test]
fn an_entry_survives_its_line() {
    let e = Entry { shaders: vec![("vertex".into(), "0123456789abcdef0123456789abcdef".into()), ("pixel".into(), "fedcba9876543210fedcba9876543210".into())], state: Some("00112233445566778899aabbccddeeff".into()) };
    assert_eq!(Entry::parse(&e.line()), Some(e.clone()));
    let c = Entry { shaders: vec![("compute".into(), "0123456789abcdef0123456789abcdef".into())], state: None };
    assert_eq!(Entry::parse(&c.line()), Some(c.clone()));
    assert_ne!(e.key(), c.key());
    // Not a path: a stage or hash that could name another file is refused.
    assert_eq!(Entry::parse(r#"{"shaders":[["../x","0123456789abcdef0123456789abcdef"]],"state":null}"#), None);
    assert_eq!(Entry::parse(r#"{"shaders":[["vertex","nothex"]],"state":null}"#), None);
    assert_eq!(Entry::parse("garbage"), None);
}

#[test]
fn warm_ids_are_not_title_ids() {
    assert!(is_warm_id(WARM_TAG | 7));
    assert!(!is_warm_id(0x7fff_1234_5678));
}

#[test]
fn refused_graphics_pipeline_cannot_be_recorded_as_compute() {
    let info = PipelineInfo {
        shaders: vec![("vertex".into(), 0), ("pixel".into(), 1)],
        graphics: None,
        graphics_bad: true,
    };
    let shaders = vec![("vertex".into(), "11".repeat(16)), ("pixel".into(), "22".repeat(16))];
    assert_eq!(record_entry(&info, &shaders, Some(&[3; 16])), None);

    let compute = PipelineInfo { shaders: vec![("compute".into(), 0)], graphics: None, graphics_bad: false };
    let compute_shaders = vec![("compute".into(), "33".repeat(16))];
    assert_eq!(record_entry(&compute, &compute_shaders, None).unwrap().state, None);
}

/// A state blob of victory-gpu's layout (`frame::gfx`): cull mode `cull`, one render target, and `junk` in every
/// padding byte, as the title's stack leaves it.
fn state(cull: u32, junk: u8) -> Vec<u8> {
    let mut b = vec![0u8; 328 + 4 + 44 + 52 + 4];
    b[332 + 4..332 + 8].copy_from_slice(&cull.to_le_bytes());
    let u = |b: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|v| b.extend_from_slice(&v.to_le_bytes()));
    for title in [false, true] {
        if title {
            u(&mut b, &[1]); // depth bounds
        } else {
            u(&mut b, &[0, 3]); // strip cut, topology
        }
        u(&mut b, &[28, 0, 0, 0, 0, 0, 0, 0, 1, 45]); // target formats, their count, the depth format
        if !title {
            u(&mut b, &[1, 0]); // samples
        }
    }
    let pad = (0..8).flat_map(|t| 8 + 40 * t + 37..8 + 40 * t + 40).chain(394..396);
    pad.for_each(|i| b[i] = junk);
    frame::gfx::GraphicsState::parse(&b).unwrap();
    b
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vkback-shaderstore-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A store as older builds left it: every state named by the blob as it came. Two pixel shaders
/// and a compute one; pipeline A under three state names, B (another state) under two, a compute pipeline, and
/// states no pipeline names.
fn old_store(d: &Path) -> PathBuf {
    let p = source_path(d);
    let mut db = shaderdb::Db::open(&p, Kind::Source).unwrap();
    let mut w = vec![];
    let mut add = |stage: &str, code: &[u8]| {
        let hash = hex(&hash16(code));
        w.push(Write::Container { stage: stage.into(), hash: hash.clone(), code: std::sync::Arc::new(code.to_vec()) });
        (stage.to_string(), hash)
    };
    let (vs, ps, cs) = (add("vertex", b"vs"), add("pixel", b"ps"), add("compute", b"cs"));
    w.push(Write::Wanted { stage: cs.0.clone(), hash: cs.1.clone() });
    for (cull, junk) in [(2, 1), (3, 1), (2, 2), (2, 3), (3, 9)] {
        let b = state(cull, junk);
        let h = hex(&hash16(&b));
        let e = Entry { shaders: vec![vs.clone(), ps.clone()], state: Some(h.clone()) };
        w.push(Write::State { hash: h, blob: b });
        w.push(Write::Pipeline { key: e.key(), line: e.line() });
    }
    let e = Entry { shaders: vec![cs], state: None };
    w.push(Write::Pipeline { key: e.key(), line: e.line() });
    for junk in 10..60 {
        let b = state(1, junk);
        w.push(Write::State { hash: hex(&hash16(&b)), blob: b });
    }
    db.write(&w).unwrap();
    p
}

fn tools(d: &Path, source: &Path) -> Tools {
    let none = d.join("none");
    Tools::offline(crate::shader::Containers::Store(Some(source.to_owned())), d.join("db").join("tr-test.sqlite"), none.clone(), none, crate::shader::Host { lanes: 64, rdna: true, min_lanes: 32, denorm: [true; 2] })
}

/// What the title's stack leaves in the padding does not name a state; everything that is read does.
#[test]
fn a_state_has_one_name_whatever_its_padding() {
    let (a, blob) = clean_state(&state(2, 0));
    assert_eq!(blob, state(2, 0));
    for junk in [1, 0x5a, 0xff] {
        assert_eq!(clean_state(&state(2, junk)), (a, blob.clone()), "junk {junk:#x}");
    }
    assert_ne!(clean_state(&state(3, 0)).0, a);
    assert_eq!(a, hash16(&blob), "named by the bytes that are stored");
}

/// The start read takes the states its pipelines name and no other row, and gives each pipeline once.
#[test]
fn the_start_read_takes_named_states_only_and_each_pipeline_once() {
    let d = scratch("start");
    let source = old_store(&d);
    let s = read_start(&tools(&d, &source), Some(&source), None);
    assert!(s.errors.is_empty(), "{:?}", s.errors);
    assert_eq!((s.recorded, s.states_read), (6, 5), "55 states are in the store");
    assert_eq!((s.pipes.len(), s.known.len(), s.warm.len(), s.again), (3, 3, 3, 3));
    let culls: Vec<Option<u32>> = s.pipes.iter().map(|p| p.graphics.as_ref().map(|g| g.cull_mode)).collect();
    assert_eq!(culls, [Some(2), Some(3), None], "in the order recorded");
    // This run's name of the same pipeline is known: not recorded again.
    let e = Entry { shaders: vec![("vertex".into(), hex(&hash16(b"vs"))), ("pixel".into(), hex(&hash16(b"ps")))], state: Some(hex(&clean_state(&state(2, 77)).0)) };
    assert!(s.known.contains(&e.key()));
    let _ = std::fs::remove_dir_all(&d);
}

/// A state the store lost: its pipeline is counted, the others come.
#[test]
fn a_pipeline_without_its_state_is_counted() {
    let d = scratch("lost");
    let source = old_store(&d);
    let e = Entry { shaders: vec![("vertex".into(), hex(&hash16(b"vs")))], state: Some("ab".repeat(16)) };
    shaderdb::Db::open(&source, Kind::Source).unwrap().write(&[Write::Pipeline { key: e.key(), line: e.line() }, Write::Pipeline { key: [9; 16], line: "torn".into() }]).unwrap();
    let s = read_start(&tools(&d, &source), Some(&source), None);
    assert_eq!((s.recorded, s.no_state, s.pipes.len()), (8, 1, 3));
    let _ = std::fs::remove_dir_all(&d);
}

/// The compacted store gives a run what the old one gives, holds each thing once, and the old file is untouched.
#[test]
fn compact_keeps_what_a_run_reads_and_leaves_the_old_file_alone() {
    let d = scratch("compact");
    let source = old_store(&d);
    let before = std::fs::read(&source).unwrap();
    let new = d.join("new").join(shaderdb::SOURCE_FILE);
    let c = compact(&source, &new).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), before);
    assert_eq!((c.states_before, c.states, c.pipelines_before, c.pipelines, c.containers, c.wanted), (55, 3, 6, 3, 3, 1));
    assert_eq!((c.unreadable, c.no_state), (0, 0));
    let (old, now) = (read_start(&tools(&d, &source), Some(&source), None), read_start(&tools(&d, &new), Some(&new), None));
    assert_eq!((old.known, old.warm, old.containers), (now.known, now.warm, now.containers));
    assert_eq!((now.recorded, now.again, now.states_read), (3, 0, 2));
    let db = shaderdb::Db::open(&new, Kind::Source).unwrap();
    assert_eq!(db.container("pixel", &hex(&hash16(b"ps"))).unwrap().as_deref(), Some(&b"ps"[..]));
    db.each_state(|h, b| {
        assert_eq!((h.to_owned(), b.to_vec()), (hex(&hash16(b)), clean_state(b).1), "named by its bytes, and clean");
        Ok(())
    })
    .unwrap();
    // Again from the new one: the same. Onto a file that is there: refused.
    drop(db);
    let twice = compact(&new, &d.join("twice.sqlite")).unwrap();
    assert_eq!((twice.states_before, twice.states, twice.pipelines_before, twice.pipelines), (3, 3, 3, 3));
    assert!(compact(&source, &new).unwrap_err().contains("is there already"));
    assert!(compact(&d.join("nothing.sqlite"), &d.join("x.sqlite")).is_err() && !d.join("x.sqlite").exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// A damaged source is said and leaves no half-made file behind.
#[test]
fn compact_refuses_a_container_that_is_not_its_name() {
    let d = scratch("damaged");
    let source = old_store(&d);
    shaderdb::Db::open(&source, Kind::Source).unwrap().write(&[Write::Container { stage: "pixel".into(), hash: "cd".repeat(16), code: std::sync::Arc::new(b"other".to_vec()) }]).unwrap();
    let new = d.join("new.sqlite");
    assert!(compact(&source, &new).unwrap_err().contains("pixel-cdcd"));
    assert!(!new.exists() && !d.join("new.sqlite-wal").exists());
    let _ = std::fs::remove_dir_all(&d);
}

fn pipe(state: &str) -> Write {
    let e = Entry { shaders: vec![("vertex".into(), hex(&hash16(b"vs")))], state: Some(state.into()) };
    Write::Pipeline { key: e.key(), line: e.line() }
}

/// A pipeline recorded under its state's clean name whose state row was lost, and again by an older build with its
/// own row of the same state: it has its state. Compacted, the state is there under its clean name.
#[test]
fn a_lost_state_is_found_under_another_name() {
    let d = scratch("found");
    let source = source_path(&d);
    let mut db = shaderdb::Db::open(&source, Kind::Source).unwrap();
    let old = state(2, 5);
    let (clean, other) = (hex(&clean_state(&old).0), hex(&clean_state(&state(3, 0)).0));
    db.write(&[
        Write::Container { stage: "vertex".into(), hash: hex(&hash16(b"vs")), code: std::sync::Arc::new(b"vs".to_vec()) },
        pipe(&clean),
        pipe(&hex(&hash16(&old))),
        Write::State { hash: hex(&hash16(&old)), blob: old.clone() },
        // Lost too, and its state only in a row no pipeline names; and one that is nowhere.
        pipe(&other),
        Write::State { hash: hex(&hash16(&state(3, 8))), blob: state(3, 8) },
        pipe(&"ab".repeat(16)),
        Write::Pipeline { key: [9; 16], line: "torn".into() },
    ])
    .unwrap();
    let s = read_start(&tools(&d, &source), Some(&source), None);
    assert_eq!((s.recorded, s.again, s.unreadable, s.no_state, s.pipes.len()), (5, 1, 1, 2, 1));
    assert_eq!(s.pipes[0].graphics.as_ref().unwrap().cull_mode, 2);
    let c = compact(&source, &d.join("new.sqlite")).unwrap();
    assert_eq!((c.states, c.pipelines, c.unreadable, c.no_state), (2, 3, 1, 2));
    let new = d.join("new.sqlite");
    let s = read_start(&tools(&d, &new), Some(&new), None);
    assert_eq!((s.recorded, s.no_state, s.pipes.len()), (3, 1, 2), "the second state is found as well");
    let _ = std::fs::remove_dir_all(&d);
}

/// What compact does not know it does not drop, and its check sees a wrong file.
#[test]
fn compact_refuses_unknown_tables_and_a_wrong_new_file() {
    let d = scratch("unknown");
    let source = old_store(&d);
    let new = d.join("new.sqlite");
    std::fs::write(d.join("new.sqlite-wal"), b"").unwrap();
    assert!(compact(&source, &new).unwrap_err().contains("is there already"));
    std::fs::remove_file(d.join("new.sqlite-wal")).unwrap();
    compact(&source, &new).unwrap();
    assert!(!d.join("new.sqlite-wal").exists() && !d.join("new.sqlite-shm").exists(), "the new database is one file");
    let sql = |p: &Path, s: &str| rusqlite::Connection::open(p).unwrap().execute_batch(s).unwrap();
    let checked = || compact::check(&shaderdb::Db::open_to_read(&source, Kind::Source).unwrap(), &new);
    checked().unwrap();
    for wrong in [
        "UPDATE pipelines SET key = x'00' WHERE rowid = 1",
        "DELETE FROM wanted",
        "UPDATE container_code SET code = x'01' WHERE stage = 'pixel'",
        "DELETE FROM states WHERE rowid = 2",
        "DELETE FROM pipelines WHERE rowid = 3",
    ] {
        std::fs::copy(&new, d.join("good")).unwrap();
        sql(&new, wrong);
        assert!(checked().is_err(), "{wrong}");
        std::fs::copy(d.join("good"), &new).unwrap();
    }
    checked().unwrap();
    sql(&source, "CREATE TABLE created (key BLOB)");
    let e = compact(&source, &d.join("next.sqlite")).unwrap_err();
    assert!(e.contains("created") && !d.join("next.sqlite").exists(), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Two runs that find other leftovers in the padding of the same state: the second adds no row.
#[test]
fn a_second_run_adds_no_state() {
    let d = scratch("runs");
    let source = source_path(&d);
    for (run, junk) in [(1u64, 0x11), (2, 0x99)] {
        let none = d.join("none");
        let t = Tools::live(Some(source.clone()), d.join("db").join("tr-test.sqlite"), none.clone(), none, crate::shader::Host { lanes: 64, rdna: true, min_lanes: 32, denorm: [true; 2] });
        for cull in [2, 3] {
            write_created(&t, true, vec![("vertex".into(), b"vs".to_vec())], Some(clean_state(&state(cull, junk))));
        }
        assert!(t.writer.as_ref().unwrap().flush(Duration::from_secs(20)));
        assert_eq!(shaderdb::Db::open(&source, Kind::Source).unwrap().count("states").unwrap(), 2, "after run {run}");
    }
    let _ = std::fs::remove_dir_all(&d);
}
