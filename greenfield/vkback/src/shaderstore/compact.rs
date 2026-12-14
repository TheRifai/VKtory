//! `vk-store compact`: the source database without the rows that say the same thing again.
//!
//! Older builds name a state by its blob as it comes, with what the title's stack left in the structs' padding
//! (`frame::gfx::clear_padding`): the same state gets a new row at each run, and a drawn pipeline a new line for each
//! name its state had when it was recorded. Measured: docs/learnings/shader-db.md.
use super::{Entry, Recorded, clean_state, hash16, hex, recorded};
use crate::fx::FxSet;
use crate::shaderdb::{Batch, Db, Kind, Write};
use std::path::Path;
use std::sync::Arc;

/// What [`compact`] read and wrote.
#[derive(Debug, Default)]
pub struct Compacted {
    pub containers: usize,
    pub wanted: usize,
    /// State rows read, and the different ones written.
    pub states_before: usize,
    pub states: usize,
    /// Pipeline lines read, and the different ones written.
    pub pipelines_before: usize,
    pub pipelines: usize,
    /// Lines that do not parse (no run uses them): left out. Pipelines whose state the store does not have: kept.
    pub unreadable: usize,
    pub no_state: usize,
}

/// Writes the source database `from` again as the new file `to`: every container and wanted shader, every different
/// state (named by its clean blob) and every different pipeline, in the order recorded. `from` is opened to read only.
/// The new file is read back and compared before this returns; after an error it is removed.
pub fn compact(from: &Path, to: &Path) -> Result<Compacted, String> {
    let beside = |ext: &str| to.with_file_name(format!("{}{ext}", to.file_name().unwrap_or_default().to_string_lossy()));
    if let Some(f) = [to.to_owned(), beside("-wal"), beside("-shm")].into_iter().find(|f| f.exists()) {
        return Err(format!("{} is there already: compact writes a new file only", f.display()));
    }
    let src = Db::open_to_read(from, Kind::Source)?;
    let r = write(&src, to).and_then(|(c, states)| check(&src, to, &states).map(|()| c));
    if r.is_err() {
        for f in [to.to_owned(), beside("-wal"), beside("-shm")] {
            let _ = std::fs::remove_file(f);
        }
    }
    r
}

fn write(src: &Db, to: &Path) -> Result<(Compacted, FxSet<[u8; 16]>), String> {
    let mut out = Batch::new(to, Kind::Source)?;
    let mut c = Compacted::default();
    for (stage, hash, _) in src.containers()? {
        let code = container(src, &stage, &hash)?;
        let n = code.len();
        out.add(Write::Container { stage, hash, code: Arc::new(code) }, n)?;
        c.containers += 1;
    }
    for (stage, hash) in src.wanted()? {
        out.add(Write::Wanted { stage, hash }, 0)?;
        c.wanted += 1;
    }
    let mut states = FxSet::default();
    src.each_state(|_, b| {
        c.states_before += 1;
        let (h, blob) = clean_state(b);
        if states.insert(h) {
            let n = blob.len();
            out.add(Write::State { hash: hex(&h), blob }, n)?;
        }
        Ok(())
    })?;
    c.states = states.len();
    let r = recorded(src)?;
    (c.pipelines_before, c.unreadable, c.pipelines) = (r.lines, r.unreadable, r.pipes.len());
    for Recorded { entry, state } in r.pipes {
        c.no_state += usize::from(entry.state.is_some() && state.is_none());
        let line = entry.line();
        let n = line.len();
        out.add(Write::Pipeline { key: entry.key(), line }, n)?;
    }
    out.flush()?;
    Ok((c, states))
}

/// The container's bytes, which must be what its name says.
fn container(db: &Db, stage: &str, hash: &str) -> Result<Vec<u8>, String> {
    let code = db.container(stage, hash)?.ok_or_else(|| format!("container {stage}-{hash} is listed without its bytes"))?;
    if hex(&hash16(&code)) != hash {
        return Err(format!("container {stage}-{hash}: its bytes are not its name's"));
    }
    Ok(code)
}

/// The new file holds what a run reads of `src`: the containers (bytes compared), the wanted list, every state of
/// `states` under its bytes' name, and the same pipelines in the same order with the same states.
fn check(src: &Db, to: &Path, states: &FxSet<[u8; 16]>) -> Result<(), String> {
    let new = Db::open_to_read(to, Kind::Source)?;
    let same = |ok: bool, what: &str| if ok { Ok(()) } else { Err(format!("{}: {what} (not used, removed)", to.display())) };
    same(new.integrity()? == "ok", "SQLite's integrity check failed")?;
    let list = src.containers()?;
    same(new.containers()? == list, "the container list differs")?;
    for (stage, hash, _) in &list {
        same(new.container(stage, hash)? == src.container(stage, hash)?, "a container's bytes differ")?;
    }
    same(new.wanted()? == src.wanted()?, "the wanted list differs")?;
    let mut n = 0;
    new.each_state(|h, b| {
        n += 1;
        let (name, clean) = clean_state(b);
        same(hex(&name) == h && clean == b && states.contains(&name), "a state is not what its name says")
    })?;
    same(n == states.len(), "a state is missing")?;
    let (old, now) = (recorded(src)?, recorded(&new)?);
    same(now.unreadable == 0 && now.again == 0, "a pipeline is there twice or unreadable")?;
    let all = |r: super::Records| r.pipes.into_iter().map(|p| (p.entry, p.state)).collect::<Vec<(Entry, Option<Vec<u8>>)>>();
    same(all(old) == all(now), "the recorded pipelines differ")
}
