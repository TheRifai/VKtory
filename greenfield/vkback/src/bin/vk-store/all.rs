//! `vk-store warm --all`: every container the store has, not only those of recorded pipelines (see the module text of
//! vk-store.rs). Some thousand more translations per translator key, so it is done in batches (a killed run keeps what
//! it has), at the lowest priority, only with room on the disk, and it names each shader it cannot translate.
use std::path::Path;
use vkback::shader::Tools;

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

/// Translates `have` in batches, the room looked at before each. How many were made.
pub fn prepare(tools: &Tools, have: &[(String, String)], base: &Path) -> Result<usize, String> {
    let mut made = 0;
    for (i, batch) in have.chunks(BATCH).enumerate() {
        enough(free_bytes(base)?)?;
        made += tools.prepare(batch);
        eprintln!("vk-store warm --all: {} of {} looked at, {made} translated", (i * BATCH + batch.len()), have.len());
    }
    Ok(made)
}

/// Each of `failed` with why, asked one by one.
pub fn name(tools: &Tools, failed: &[&(String, String)]) {
    for (stage, hash) in failed.iter().take(REASONS) {
        let why = tools.translate(stage, hash).err().unwrap_or_else(|| "translated alone, not in its batch".into());
        println!("  not translatable: {stage} {hash}: {}", why.lines().next().unwrap_or(""));
    }
    if failed.len() > REASONS {
        println!("  and {} more", failed.len() - REASONS);
    }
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
}
