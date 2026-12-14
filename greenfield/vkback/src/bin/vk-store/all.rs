//! `vk-store warm --all`: every container the store has, not only those of recorded pipelines (see the module text of
//! vk-store.rs). Some thousand more translations per translator key, so it is done in batches (a killed run keeps what
//! it has), at the lowest priority, only with room on the disk, and it names each shader it cannot translate.
use std::path::Path;
use std::sync::atomic::Ordering::Relaxed;
use vkback::shader::{Tools, DB_ERRORS};

/// Free space the store's disk must have: one key's whole store is ~3.6 GB, and a full disk would stop the game's
/// saves and every other writer.
const ROOM: u64 = 20 << 30;
/// Shaders a batch.
const BATCH: usize = 1000;
/// Shaders whose reason is asked for, one by one (19 of 19,166 do not translate).
const REASONS: usize = 200;

/// Whether `free` bytes are enough.
fn enough(free: u64) -> Result<(), String> {
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    if free >= ROOM { Ok(()) } else { Err(format!("--all: {:.1} GB free on the store's disk, {:.0} GB wanted (`vk-store gc` lists keys nobody uses)", gb(free), gb(ROOM))) }
}

fn free_bytes(dir: &Path) -> Result<u64, String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: a C string and a struct the call fills; zeroes are a valid `statvfs`.
    let (r, s) = unsafe {
        let mut s: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &raw mut s), s)
    };
    if r == 0 { Ok(s.f_bavail * s.f_frsize) } else { Err(format!("{}: {}", dir.display(), std::io::Error::last_os_error())) }
}

/// Before the work: the room, and this process and the tools it starts behind everything else.
pub fn start(base: &Path) -> Result<(), String> {
    std::fs::create_dir_all(base).map_err(|e| format!("{}: {e}", base.display()))?;
    enough(free_bytes(base)?)?;
    // SAFETY: changes this process's priority only.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) } != 0 {
        eprintln!("vk-store warm --all: not at the lowest priority: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Translates `have` in batches, the room looked at before each; stops when the database does not take what was made.
/// How many were made.
pub fn prepare(tools: &Tools, have: &[(String, String)], base: &Path) -> Result<usize, String> {
    let mut made = 0;
    for (i, batch) in have.chunks(BATCH).enumerate() {
        enough(free_bytes(base)?)?;
        let errors = DB_ERRORS.load(Relaxed);
        made += tools.prepare(batch);
        if DB_ERRORS.load(Relaxed) != errors {
            return Err(format!("--all: the translations database failed in batch {}; {made} translated before that are kept", i + 1));
        }
        eprintln!("vk-store warm --all: {} of {} looked at, {made} translated", (i * BATCH + batch.len()), have.len());
    }
    Ok(made)
}

/// The shaders the batches did not make, once more and one by one: how many are made now, and a line with the reason
/// for each of the others.
pub fn again(tools: &Tools, failed: &[&(String, String)]) -> (usize, Vec<String>) {
    let (mut made, mut lines) = (0, vec![]);
    for (stage, hash) in failed.iter().take(REASONS) {
        match tools.translate(stage, hash) {
            Ok(_) => made += 1,
            Err(e) => lines.push(format!("  not translatable: {stage} {hash}: {}", reason(&e))),
        }
    }
    if failed.len() > REASONS {
        lines.push(format!("  and {} more, not asked one by one", failed.len() - REASONS));
    }
    (made, lines)
}

/// The first line of `e` that says something.
fn reason(e: &str) -> &str {
    e.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no reason given")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_without_room_stops_it() {
        assert!(enough(ROOM).is_ok());
        let e = enough(ROOM - 1).unwrap_err();
        assert!(e.contains("20 GB wanted"), "{e}");
        assert!(free_bytes(&std::env::temp_dir()).unwrap() > 0);
        assert!(free_bytes(Path::new("/no/such/folder")).is_err());
    }

    #[test]
    fn a_reason_is_never_an_empty_line() {
        assert_eq!(reason("\n  \n dxil-spirv: no\nmore"), "dxil-spirv: no");
        assert_eq!(reason("\n"), "no reason given");
    }
}
