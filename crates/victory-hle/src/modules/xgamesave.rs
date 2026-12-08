//! XGameSave: the user's game saves, kept on the host under the title's
//! data directory, next to persistent local storage (`runtime::Title::
//! saves`), never in the cache. A provider is a folder per user and
//! service configuration, a container a folder in it.
//!
//! An update is all or nothing, as documented: each one writes a complete
//! new version of the container (`v<N>.new/`, unchanged blobs hard-linked
//! from the previous version), flushed to disk, and one directory rename
//! commits it (`v<N>`); the highest committed version is the container.
//! A crash leaves the old version or the new one, never a mix; leftovers
//! are removed on sight. Deleting a container renames it away first.
//!
//! Names are exact: a version's `manifest` holds the container's name, its
//! display name and the blob names (blob `i` is the file `i`), so case,
//! characters the host forbids, reserved device names and length never
//! reach a file name. A container's folder is its name made safe (and
//! shortened) plus a hash of the exact name, so names differing only in
//! case get different folders. Offline there is no cloud copy, so nothing
//! ever needs a sync.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CString, c_char, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::AtomicBool;

#[cfg(test)]
thread_local! {
    /// Test hook: make `hard_link` fail on this thread, so the copy fallback runs on any filesystem
    /// (NTFS's 1024-link limit is only one way to reach that failure). Per thread: tests run in parallel.
    static FAIL_LINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `std::fs::hard_link`, except where a test made it fail (`FAIL_LINK`).
fn hard_link(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    #[cfg(test)]
    if FAIL_LINK.with(|f| f.get()) {
        return Err(std::io::Error::other("hard link failure injected by a test"));
    }
    std::fs::hard_link(from, to)
}

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{savelog, storage, xuser};
use crate::runtime;

pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
/// As the title (2026) asks for it; every slot it calls takes
/// the public API's arguments in the same order as under the provider's
/// own id (older titles).
pub const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub static OBJECT: Object = Object::new("game save", &VTABLE);
pub const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

// The public API's error codes.
pub const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

/// Per user and title, as documented.
const QUOTA: u64 = 256 << 20;
/// What one update may write in all, as documented.
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
/// Readable part of a container's folder name, at most.
const READABLE: usize = 100;

/// Every save operation, so none sees another's half-made version.
static SAVES: Mutex<()> = Mutex::new(());

fn saves_lock() -> std::sync::MutexGuard<'static, ()> {
    SAVES.lock().unwrap_or_else(|e| e.into_inner())
}

/// `name` as a file name: letters, digits, `-` and `_` stay, every other
/// byte becomes `%XX`. The result never contains a dot.
fn file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The container's folder: its name made safe, cut short, then `~` and a
/// hash of the exact name (64-bit FNV-1a, stable across builds).
fn container_dir(root: &Path, name: &str) -> PathBuf {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE); // ASCII only
    root.join(format!("{readable}~{hash:016x}"))
}

/// Documented: the path part (up to the last `/`) letters, digits, `_` and
/// `/`; the file part letters, digits, `_`, `.` and `-`, not empty, not
/// ending in `.`, no `..`; 256 characters at most.
fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A committed version of a container.
struct Version {
    dir: PathBuf,
    /// The highest version number any entry in the container's folder
    /// carries, readable or not; the next commit goes above it.
    highest: u64,
    name: String,
    display: String,
    /// Blob names; blob `i` is the file `i`.
    blobs: Vec<String>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn sizes(&self) -> Vec<(String, u64)> {
        let size = |i| std::fs::metadata(self.blob(i)).map_or(0, |m| m.len());
        let blobs = self.blobs.iter().enumerate();
        blobs.map(|(i, n)| (n.clone(), size(i))).collect()
    }
}

/// The manifest: length-prefixed strings (u32 LE): container name, display
/// name, then each blob name.
fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

/// The number of a version folder exactly as [`commit`] names it (`v1`,
/// `v2`, ...); `None` for anything else, such as `v01`, `v+1` or `v0`.
fn version_number(file: &str) -> Option<u64> {
    let n = file.strip_prefix('v')?.parse::<u64>().ok()?;
    (n > 0 && format!("v{n}") == file).then_some(n)
}

/// A candidate versioned container's leaf is a safe-name prefix and exactly
/// sixteen lowercase hex digits after its separator. It is only a shape check;
/// manifests still have to agree with the hash before a readable folder is used.
fn container_folder_shape(file: &str) -> bool {
    let Some((readable, hash)) = file.rsplit_once('~') else {
        return false;
    };
    !readable.is_empty()
        && readable.len() <= READABLE
        && readable
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'%'))
        && hash.len() == 16
        && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct VersionEntry {
    path: PathBuf,
    name: String,
    number: Option<u64>,
    is_dir: bool,
}

/// Reads version names, numbers and directory types without cleaning them.
/// Validation and `current` share this inventory so neither scans twice.
fn version_entries(dir: &Path) -> std::io::Result<Vec<VersionEntry>> {
    Ok(std::fs::read_dir(dir)?
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            VersionEntry {
                path: entry.path(),
                number: version_number(&name),
                is_dir: entry.file_type().is_ok_and(|ty| ty.is_dir()),
                name,
            }
        })
        .collect())
}

/// Reads names from committed manifests without calling `current`, which can
/// remove `.new` folders and superseded versions before the path is validated.
fn readable_container_names(dir: &Path, entries: &[VersionEntry]) -> Vec<String> {
    let mut versions: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry.number.filter(|_| entry.is_dir))
        .collect();
    versions.sort_unstable_by(|a, b| b.cmp(a));

    versions
        .into_iter()
        .filter_map(|number| load(&dir.join(format!("v{number}"))).ok().flatten())
        .map(|(name, _, _)| name)
        .collect()
}

/// A name-readable folder must be exactly the path produced for every name in
/// its readable manifests. If no name can be read, the strict shape check is
/// the available evidence and the normal container scan may handle it.
fn mismatched_container_name(
    root: &Path,
    dir: &Path,
    entries: &[VersionEntry],
    gone: bool,
) -> Option<String> {
    readable_container_names(dir, entries).into_iter().find(|name| {
        let expected = container_dir(root, name);
        let expected = if gone { expected.with_extension("gone") } else { expected };
        expected != dir
    })
}

/// The names in version folder `dir`: container, display, blobs; `None` if
/// its manifest is missing or does not parse.
fn load(dir: &Path) -> std::io::Result<Option<(String, String, Vec<String>)>> {
    let bytes = match std::fs::read(dir.join(MANIFEST)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(mut names) = parse_manifest(&bytes) else {
        return Ok(None);
    };
    let blobs = names.split_off(2);
    let [name, display] = <[String; 2]>::try_from(names).expect("two names, checked by the parser");
    Ok(Some((name, display, blobs)))
}

/// The container's newest readable committed version, if any. Removes what
/// a crash left: unfinished versions, and versions older than that one.
/// An unreadable newer folder (a stray, or a broken manifest) is neither
/// taken nor removed, and never costs the version below it.
fn current(dir: &Path) -> std::io::Result<Option<Version>> {
    current_with_entries(dir, version_entries(dir)?)
}

fn current_with_entries(
    dir: &Path,
    entries: Vec<VersionEntry>,
) -> std::io::Result<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for entry in entries {
        if entry.name.ends_with(".new") {
            std::fs::remove_dir_all(&entry.path)?;
        } else if let Some(n) = entry.number {
            highest = highest.max(n);
            if entry.is_dir {
                committed.push(n);
            }
        }
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    if committed.is_empty() {
        return Ok(None);
    }
    for (at, &number) in committed.iter().enumerate() {
        let version = dir.join(format!("v{number}"));
        let Some((name, display, blobs)) = load(&version)? else {
            continue;
        };
        for old in &committed[at + 1..] {
            std::fs::remove_dir_all(dir.join(format!("v{old}")))?;
        }
        return Ok(Some(Version {
            dir: version,
            highest,
            name,
            display,
            blobs,
        }));
    }
    // Versions exist but none reads: keep them all, and refuse.
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "no save version has a readable manifest",
    ))
}

/// The version of container `name` in `dir`; none for a missing container
/// or another name that hashes alike.
fn current_named(dir: &Path, name: &str) -> std::io::Result<Option<Version>> {
    match current(dir) {
        Ok(v) => Ok(v.filter(|v| v.name == name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Reports changed text for a folder once per occurrence; a repeat is quiet.
fn report_folder_once(path: &Path, latest_text: String, report: impl FnOnce()) {
    static REPORTED: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());
    let should_report = {
        let mut reported = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        match reported.iter_mut().find(|(seen_path, _)| seen_path == path) {
            Some((_, previous)) if previous == &latest_text => false,
            Some((_, previous)) => {
                *previous = latest_text.clone();
                true
            }
            None => {
                reported.push((path.to_path_buf(), latest_text.clone()));
                true
            }
        }
    };
    if should_report {
        #[cfg(test)]
        FOLDER_REPORTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((path.to_path_buf(), latest_text));
        report();
    }
}

#[cfg(test)]
static FOLDER_REPORTS: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

fn report_unreadable_versioned_container(path: &Path, error: &std::io::Error, context: &str) {
    let error = error.to_string();
    report_folder_once(path, error.clone(), || {
        tracing::error!(
            folder = %path.display(),
            error = %error,
            "{context}: could not read game save container"
        );
    });
}

fn warn_foreign_folder_once(path: &Path, mismatched_name: Option<&str>) {
    let message = mismatched_name.map_or_else(
        || "not a game save container of this build; left untouched".to_owned(),
        |name| format!("manifest names container {name:?}, not this folder; left untouched"),
    );
    report_folder_once(path, message.clone(), || {
        tracing::warn!(folder = %path.display(), "{message}");
    });
}

/// Where a crash test stops the process (test builds only).
fn step() {
    #[cfg(test)]
    tests::crash_point();
}

/// A blob of a new version: new data, or the previous version's file.
enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

/// Writes version `number` of the container in `dir` and commits it.
fn commit(
    dir: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
) -> std::io::Result<()> {
    let staged = dir.join(format!("v{number}.new"));
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    std::fs::create_dir_all(&staged)?;
    let write = |path: PathBuf, data: &[u8]| -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        file.write_all(data)?;
        file.sync_all()
    };
    for (i, (_, source)) in blobs.iter().enumerate() {
        let path = staged.join(i.to_string());
        match source {
            Source::Data(data) => write(path, data)?,
            // Files are never changed in place, so sharing one is safe.
            Source::Kept(from) => {
                hard_link(from, &path).or_else(|_| write(path, &std::fs::read(from)?))?
            }
        }
        step();
    }
    let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
    write(staged.join(MANIFEST), &manifest(name, display, &names))?;
    step();
    std::fs::rename(&staged, dir.join(format!("v{number}")))?;
    step();
    Ok(())
}

/// The containers under a provider's root, by exact name. Only hash-shaped
/// `name~hash` folders whose readable manifests agree with their path are
/// containers; only these reach `current` and its unreadable-container report.
/// A `name~hash.gone` folder is one [`delete`] set aside and is removed here.
/// Any other folder is left as it is, unlisted and named once.
fn containers(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let file = entry.file_name().to_string_lossy().into_owned();
        if !path.is_dir() {
            continue;
        }
        // No conversion from the older layout: no build wrote it, and such a folder cannot be
        // distinguished from user data (#78, rule 33). The same holds for tilde folders that fail
        // the shape or manifest-name check; leave them untouched and unlisted.
        if let Some(base) = file.strip_suffix(".gone") {
            if !container_folder_shape(base) {
                warn_foreign_folder_once(&path, None);
            } else {
                match version_entries(&path) {
                    Ok(entries) => {
                        let mismatch = mismatched_container_name(root, &path, &entries, true);
                        if mismatch.is_none() {
                            let _ = std::fs::remove_dir_all(&path);
                        } else {
                            warn_foreign_folder_once(&path, mismatch.as_deref());
                        }
                    }
                    Err(_) => warn_foreign_folder_once(&path, None),
                }
            }
        } else {
            if !container_folder_shape(&file) {
                warn_foreign_folder_once(&path, None);
            } else {
                match version_entries(&path) {
                    Ok(entries) => {
                        let mismatch =
                            mismatched_container_name(root, &path, &entries, false);
                        if let Some(name) = mismatch {
                            warn_foreign_folder_once(&path, Some(&name));
                        } else {
                            match current_with_entries(&path, entries) {
                                Ok(Some(v)) => out.push((v.name, path)),
                                Ok(None) => {}
                                Err(e) => report_unreadable_versioned_container(
                                    &path,
                                    &e,
                                    "while listing containers",
                                ),
                            }
                        }
                    }
                    Err(e) => report_unreadable_versioned_container(
                        &path,
                        &e,
                        "while listing containers",
                    ),
                }
            }
        }
    }
    out.sort();
    out
}

fn used_bytes(root: &Path) -> u64 {
    let mut total = 0;
    for (name, dir) in containers(root) {
        match current_named(&dir, &name) {
            Ok(Some(version)) => {
                total += version.sizes().iter().map(|(_, size)| size).sum::<u64>();
            }
            Ok(None) => {}
            Err(e) => report_unreadable_versioned_container(&dir, &e, "while counting quota"),
        }
    }
    total
}

struct Provider {
    root: PathBuf,
}
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    /// Blob writes (`Some`) and deletions (`None`), in order.
    changes: Vec<(String, Option<Vec<u8>>)>,
}

/// A handle we gave out.
fn get<'a, T>(handle: *const T) -> Option<&'a T> {
    // SAFETY: handles are boxes we created and the title has not closed.
    unsafe { handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(handle: *mut T) {
    if !handle.is_null() {
        // SAFETY: as in `get`; closing ends the handle.
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl Provider {
    /// The provider for the only user and `config` (the service
    /// configuration id), under `saves`. An empty id names no
    /// configuration, like none: as a folder name it would be the user's
    /// folder itself, where the other configurations' folders are. An unreadable `name~hash`
    /// folder is reported once while its error text stays the same
    /// and is not listed.
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config.filter(|c| !c.is_empty()).unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        std::fs::create_dir_all(&root).map_err(|_| NO_ACCESS)?;
        let _saves = saves_lock();
        // At start: removes the folders `delete` set aside, and names any folder
        // that is not a container. `containers` validates the name shape and
        // any readable manifest before `current` can clean or report the folder.
        containers(&root);
        Ok(Provider { root })
    }

    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        remaining(&self.root)
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(&self.root, name),
        }
    }
}

/// Quota left under a provider's root, or less if the host disk is fuller.
fn remaining(root: &Path) -> u64 {
    QUOTA
        .saturating_sub(used_bytes(root))
        .min(storage::disk_free(root))
}

/// Why an update writing `written` bytes, `replaced` of them over blobs it
/// replaces, does not fit: past the per-user quota (`used` bytes kept), or
/// past the host disk's `free` bytes, which is not the user's quota (the
/// new version is written before the old one goes, so nothing it replaces
/// counts there).
fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &std::io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save");
    if e.kind() == std::io::ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    /// Applies the update as one new version of the container.
    fn submit(&self) -> HRESULT {
        let _saves = saves_lock();
        let current = match current(&self.dir) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return io_error(&self.dir, &e),
        };
        if current.as_ref().is_some_and(|v| v.name != self.name) {
            // Another container's name hashes alike: never mix the two.
            return NO_ACCESS;
        }
        // The blobs after the update: name → new data or the kept file.
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|v| {
                let kept = v.blobs.iter().enumerate();
                kept.map(|(i, n)| (n.as_str(), Source::Kept(v.blob(i))))
            })
            .collect();
        for (name, data) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(data) = data {
                blobs.push((name, Source::Data(data)));
            }
        }
        blobs.sort_by(|a, b| a.0.cmp(b.0));
        let written: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(d) => d.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if written > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |v| {
            let sizes = v.sizes();
            let changed = sizes.iter().filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n));
            changed.map(|(_, size)| size).sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root);
        if let Some(hr) = no_room(written as u64, replaced, used_bytes(root), free) {
            return hr;
        }
        let display = self.display.as_deref();
        let display = display.or(current.as_ref().map(|v| v.display.as_str()));
        let number = current.as_ref().map_or(1, |v| v.highest + 1);
        if let Err(e) = commit(&self.dir, number, &self.name, display.unwrap_or(""), &blobs) {
            return io_error(&self.dir, &e);
        }
        // The old version is garbage now; a crash here leaves it for later.
        if let Some(old) = &current {
            let _ = std::fs::remove_dir_all(&old.dir);
            step();
        }
        S_OK
    }
}

/// Deletes a container: renamed away (one step), then removed.
fn delete(root: &Path, name: &str) -> HRESULT {
    let _saves = saves_lock();
    let dir = container_dir(root, name);
    match current_named(&dir, name) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(e) => return io_error(&dir, &e),
    }
    let gone = dir.with_extension("gone");
    let _ = std::fs::remove_dir_all(&gone);
    step();
    if let Err(e) = std::fs::rename(&dir, &gone) {
        return io_error(&dir, &e);
    }
    step();
    let _ = std::fs::remove_dir_all(&gone);
    S_OK
}

/// Reads the named blobs (all of them for `None`) of a container.
fn read(c: &Container, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let version = current_named(&c.dir, &c.name)
        .map_err(|e| io_error(&c.dir, &e))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.clone());
    names
        .into_iter()
        .map(|name| {
            let i = version.blobs.iter().position(|b| *b == name).ok_or(BLOB_NOT_FOUND)?;
            let data = std::fs::read(version.blob(i)).map_err(|e| io_error(&c.dir, &e))?;
            Ok((name, data))
        })
        .collect()
}

/// One blob as the public API lays it out: name, size, data.
const BLOB: usize = 24;

/// Blobs laid out as the title reads them: the blob array, then each name
/// (NUL-terminated) and its data, with pointers `base` plus offset.
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Vec<u8> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    out
}

/// The names a title passes (`count` strings, or all blobs if null).
fn names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the title passes `count` strings.
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

type This = *const Object;
type ContainerCallback = extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

/// Calls `callback` with the information of each container that passes
/// `keep` until it returns false; never under our lock (it may call us).
/// Returns how many it reported.
fn report(root: &Path, keep: impl Fn(&str) -> bool, context: *mut c_void, callback: ContainerCallback) -> usize {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        containers(root)
            .into_iter()
            .filter(|(name, _)| keep(name))
            .filter_map(|(name, dir)| match current_named(&dir, &name) {
                Ok(version) => version,
                Err(e) => {
                    report_unreadable_versioned_container(&dir, &e, "while reporting container info");
                    None
                }
            })
            .map(|v| {
                let modified = std::fs::metadata(v.dir.join(MANIFEST))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                let size = v.sizes().iter().map(|(_, s)| s).sum();
                let count = v.blobs.len() as u32;
                (cstring(&v.name), cstring(&v.display), count, size, modified)
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&info, context) {
            return infos.len();
        }
    }
    infos.len()
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "system" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let call = savelog::start("InitializeProviderAsync");
    let config = text(config);
    let saves = runtime::title().saves();
    let result = if saves.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Err(NO_ACCESS)
    } else {
        Provider::open(&saves, config.as_deref()).map(|p| xasync::bytes(give(p)))
    };
    let outcome = result.as_ref().err().copied().unwrap_or(S_OK);
    let queue = queue_of(block);
    let hr = xasync::finished_with(block, (&raw const INIT).cast(), result);
    call.end(hr, format_args!("config={config:?} outcome={:#010x} queue={queue}", outcome as u32))
}

/// The block's queue, for the save log. Call it before the block is completed (`finished`,
/// `finished_with`, `pending_with`): once completed, the title may take the result on another
/// thread and free or reuse the block (docs/learnings/save.md, "The save log reads the block
/// before completing it").
fn queue_of(block: *const AsyncBlock) -> String {
    // SAFETY: the title's block, valid during the call that passed it until that call completes
    // it; every caller reads it before completing. Its queue handle (null: the process queue) is
    // one the title has not closed while it starts a call on it, so `describe_queue`'s temporary
    // reference to it is taken and dropped while it is open.
    unsafe { block.as_ref() }.map_or("no block".into(), |b| xasync::describe_queue(b.queue))
}
extern "system" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    out: *mut *mut Provider,
) -> HRESULT {
    let call = savelog::start("InitializeProviderResult");
    call.end(xasync::result(block, (&raw const INIT).cast(), out), format_args!(""))
}
extern "system" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "system" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let call = savelog::start("GetRemainingQuotaAsync");
    let result = get(provider)
        .ok_or(E_INVALIDARG)
        .map(|p| p.remaining() as i64);
    let left = result.ok();
    let queue = queue_of(block);
    let hr = xasync::finished_with(block, (&raw const QUOTA_CALL).cast(), result.map(xasync::bytes));
    call.end(hr, format_args!("left={left:?} queue={queue}"))
}
extern "system" fn quota_result(_: This, block: *mut AsyncBlock, out: *mut i64) -> HRESULT {
    let call = savelog::start("GetRemainingQuotaResult");
    call.end(xasync::result(block, (&raw const QUOTA_CALL).cast(), out), format_args!(""))
}

extern "system" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let call = savelog::start("DeleteContainerAsync");
    let name = text(name);
    let outcome = delete_named(provider, name.as_deref());
    let queue = queue_of(block);
    let hr = xasync::finished(block, (&raw const DELETE).cast(), outcome);
    call.end(hr, format_args!("container={name:?} outcome={:#010x} queue={queue}", outcome as u32))
}

/// Deletes container `name` of `provider`, checking both.
fn delete_named(provider: *const Provider, name: Option<&str>) -> HRESULT {
    match (get(provider), name) {
        (Some(p), Some(name)) if valid_container(name) => delete(&p.root, name),
        (Some(_), Some(_)) => INVALID_CONTAINER_NAME,
        _ => E_INVALIDARG,
    }
}
extern "system" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let call = savelog::start("DeleteContainerResult");
    let none = std::ptr::null_mut();
    let hr = xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast());
    call.end(hr, format_args!(""))
}

/// Reports the container if it exists; a missing one is no error, the
/// callback just does not run.
extern "system" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let call = savelog::start("GetContainerInfo");
    let name = text(name);
    let mut found = 0;
    let hr = match (get(provider), name.as_deref(), callback) {
        (Some(_), Some(n), Some(_)) if !valid_container(n) => INVALID_CONTAINER_NAME,
        (Some(p), Some(n), Some(callback)) => {
            found = report(&p.root, |c| c == n, context, callback);
            S_OK
        }
        _ => E_INVALIDARG,
    };
    call.end(hr, format_args!("container={name:?} found={found}"))
}

extern "system" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let call = savelog::start("EnumerateContainerInfo");
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return call.end(E_INVALIDARG, format_args!(""));
    };
    let found = report(&p.root, |_| true, context, callback);
    call.end(S_OK, format_args!("found={found}"))
}

/// The container exists once an update to it is submitted.
extern "system" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    out: *mut *mut Container,
) -> HRESULT {
    let call = savelog::start("CreateContainer");
    let name = text(name);
    let hr = match (get(provider), name.as_deref()) {
        (Some(_), Some(n)) if !valid_container(n) => INVALID_CONTAINER_NAME,
        (Some(p), Some(n)) => put(out, give(p.container(n))),
        _ => E_INVALIDARG,
    };
    call.end(hr, format_args!("container={name:?}"))
}
extern "system" fn close_container(_: This, container: *mut Container) {
    take(container);
}

extern "system" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let call = savelog::start("EnumerateBlobInfo");
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return call.end(E_INVALIDARG, format_args!(""));
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        match current_named(&c.dir, &c.name) {
            Ok(Some(version)) => version.sizes(),
            Ok(None) => Vec::new(),
            Err(e) => {
                report_unreadable_versioned_container(&c.dir, &e, "while enumerating blobs");
                Vec::new()
            }
        }
    };
    let blobs: Vec<_> = blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)).collect();
    let seen = savelog::blobs(blobs.iter().map(|(n, s)| (n.as_str(), Some(*s as usize))));
    for (name, size) in blobs {
        let name = cstring(&name);
        let info = BlobInfo {
            name: name.as_ptr(),
            size: size as u32,
        };
        if !callback(&info, context) {
            break;
        }
    }
    call.end(S_OK, format_args!("container={:?} prefix={prefix:?} blobs={seen}", c.name))
}

extern "system" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    let call = savelog::start("ReadBlobData");
    let Some(c) = get(container) else {
        return call.end(E_INVALIDARG, format_args!(""));
    };
    // SAFETY: the title passes its count.
    let wanted = unsafe { count.as_ref() }.copied().unwrap_or(0);
    let blobs = match read(c, names(blob_names, wanted)) {
        Ok(blobs) => blobs,
        Err(hr) => return call.end(hr, format_args!("container={:?}", c.name)),
    };
    let seen = savelog::blobs(blobs.iter().map(|(n, d)| (n.as_str(), Some(d.len()))));
    let bytes = layout(&blobs, out as usize);
    let hr = if out.is_null() || size < bytes.len() {
        BUFFER_TOO_SMALL
    } else {
        // SAFETY: the buffer holds `size` bytes, checked above.
        unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
        put(count, blobs.len() as u32)
    };
    call.end(hr, format_args!("container={:?} blobs={seen} buffer={size}", c.name))
}

/// Read at once; the result holds the layout with pointers relative to the
/// title's buffer, fixed up when the title takes it.
extern "system" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let call = savelog::start("ReadBlobDataAsync");
    let mut seen = String::new();
    let result = match get(container) {
        Some(c) => read(c, names(blob_names, count)).map(|blobs| {
            seen = savelog::blobs(blobs.iter().map(|(n, d)| (n.as_str(), Some(d.len()))));
            layout(&blobs, 0)
        }),
        None => Err(E_INVALIDARG),
    };
    let outcome = result.as_ref().err().copied().unwrap_or(S_OK);
    let name = get(container).map(|c| c.name.clone());
    let queue = queue_of(block);
    let hr = xasync::finished_with(block, (&raw const READ).cast(), result);
    call.end(hr, format_args!("container={name:?} blobs={seen} outcome={:#010x} queue={queue}", outcome as u32))
}
extern "system" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let call = savelog::start("ReadBlobDataResult");
    let hr = read_result_inner(block, size, out, count);
    call.end(hr, format_args!("buffer={size}"))
}
fn read_result_inner(block: *mut AsyncBlock, size: usize, out: *mut u8, count: *mut u32) -> HRESULT {
    let mut used = 0;
    let hr = xasync::XAsyncGetResult(block, (&raw const READ).cast(), size, out.cast(), &mut used);
    // The documented error for a small buffer; the result stays for a
    // retry with a larger one.
    if hr == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if hr < 0 {
        return hr;
    }
    // The first name follows the blob array, so its offset gives the count.
    let blobs = if used == 0 {
        0
    } else {
        // SAFETY: the result holds at least one blob entry.
        unsafe { out.cast::<usize>().read_unaligned() / BLOB }
    };
    for i in 0..blobs {
        for field in [0, 16] {
            // SAFETY: within the blob array just written.
            unsafe {
                let p = out.add(i * BLOB + field).cast::<usize>();
                p.write_unaligned(p.read_unaligned() + out as usize);
            }
        }
    }
    put(count, blobs as u32)
}

extern "system" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    out: *mut *mut Update,
) -> HRESULT {
    let call = savelog::start("CreateUpdate");
    let Some(c) = get(container) else {
        return call.end(E_INVALIDARG, format_args!(""));
    };
    let display = text(display);
    let hr = put(
        out,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: display.clone(),
            changes: Vec::new(),
        }),
    );
    call.end(hr, format_args!("container={:?} display={display:?}", c.name))
}
extern "system" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "system" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    let call = savelog::start("SubmitBlobWrite");
    let hr = write_blob_inner(update, name, data, size);
    // SAFETY: as below.
    let container = unsafe { update.as_ref() }.map(|u| u.name.clone());
    call.end(hr, format_args!("container={container:?} blob={:?} bytes={size}", text(name)))
}
fn write_blob_inner(update: *mut Update, name: *const c_char, data: *const u8, size: usize) -> HRESULT {
    // SAFETY: a handle we gave out; the title does not use it concurrently.
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (data.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let data = if size == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `size` bytes.
        unsafe { std::slice::from_raw_parts(data, size) }.to_vec()
    };
    update.changes.push((name, Some(data)));
    S_OK
}

extern "system" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    let call = savelog::start("SubmitBlobDelete");
    let blob = text(name);
    // SAFETY: as in `write_blob`.
    let hr = match (unsafe { update.as_mut() }, blob.clone()) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    };
    call.end(hr, format_args!("blob={blob:?}"))
}

extern "system" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    let call = savelog::start("SubmitUpdateAsync");
    let detail = update_detail(update);
    let queue = queue_of(block);
    let Some(u) = get(update).cloned() else {
        let hr = xasync::finished(block, (&raw const SUBMIT).cast(), E_INVALIDARG);
        call.end(hr, format_args!("{detail} outcome={:#010x} queue={queue}", E_INVALIDARG as u32));
        return hr;
    };
    // The title's thread is not blocked on the writes and fsync: the submit runs on a thread of
    // `pending_with`, which completes the async call when it is done. Submits apply in the order
    // the title made them (`SubmitTurn`): each builds on the version before it, so a later one
    // finishing first would let the earlier one's blobs win.
    let turn = SubmitTurn::take();
    let done = savelog::start("SubmitUpdateAsync done");
    let done_detail = detail.clone();
    let hr = xasync::pending_with(block, (&raw const SUBMIT).cast(), move || {
        let outcome = turn.wait_and(|| u.submit());
        done.end(outcome, format_args!("{done_detail} outcome={:#010x}", outcome as u32));
        if outcome < 0 { Err(outcome) } else { Ok(Vec::new()) }
    });
    call.end(hr, format_args!("{detail} pending queue={queue}"))
}

/// A submit's place in the order the title made the calls: the next submit runs only after
/// every earlier one finished (successfully or not).
struct SubmitTurn(u64);

/// (next ticket to hand out, ticket whose turn it is) and the wake-up for the waiting submits.
static SUBMIT_TURNS: (Mutex<(u64, u64)>, std::sync::Condvar) = (Mutex::new((0, 0)), std::sync::Condvar::new());

impl SubmitTurn {
    /// On the title's thread, at the call: the next place.
    fn take() -> SubmitTurn {
        let mut t = SUBMIT_TURNS.0.lock().unwrap_or_else(|e| e.into_inner());
        t.0 += 1;
        SubmitTurn(t.0 - 1)
    }

    /// Waits for this place, runs `f`, then hands the turn on (also when `f` panics).
    fn wait_and(self, f: impl FnOnce() -> HRESULT) -> HRESULT {
        struct Next;
        impl Drop for Next {
            fn drop(&mut self) {
                SUBMIT_TURNS.0.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                SUBMIT_TURNS.1.notify_all();
            }
        }
        let mut t = SUBMIT_TURNS.0.lock().unwrap_or_else(|e| e.into_inner());
        while t.1 != self.0 {
            t = SUBMIT_TURNS.1.wait(t).unwrap_or_else(|e| e.into_inner());
        }
        drop(t);
        let _next = Next;
        f()
    }
}

/// An update's container, display name and blob changes, for the save log.
fn update_detail(update: *const Update) -> String {
    let Some(u) = get(update) else {
        return "update=null".into();
    };
    let changes = savelog::blobs(u.changes.iter().map(|(n, d)| (n.as_str(), d.as_ref().map(Vec::len))));
    format!("container={:?} display={:?} blobs={changes}", u.name, u.display)
}
extern "system" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let call = savelog::start("SubmitUpdateResult");
    let none = std::ptr::null_mut();
    let hr = xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast());
    call.end(hr, format_args!(""))
}

/// A save slot we do not answer yet: E_NOTIMPL, logged loudly every time
/// (rule 32; save calls are rare). None of the user's play logs up to
/// 2026-11-29 shows the title calling one; it saves through the async calls.
extern "system" fn unanswered<const SLOT: usize>(this: This) -> HRESULT {
    let what = match SLOT {
        3 => "InitializeProvider, blocking",
        7 => "GetRemainingQuota, blocking",
        10 => "DeleteContainer, blocking",
        15 => "EnumerateContainerInfoByName",
        18 => "EnumerateBlobInfo, all blobs",
        27 => "SubmitUpdate, blocking",
        _ => "unknown",
    };
    savelog::unanswered(SLOT * 8, what);
    missing::<SLOT>(this)
}

static VTABLE: Methods<30> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    unanswered::<3> as *const (),         // 0x18 initialize (blocking)
    initialize_async as *const (),     // 0x20
    initialize_result as *const (),    // 0x28
    close_provider as *const (),       // 0x30
    unanswered::<7> as *const (),         // 0x38 remaining quota (blocking)
    quota_async as *const (),          // 0x40
    quota_result as *const (),         // 0x48
    unanswered::<10> as *const (),        // 0x50 delete (blocking)
    delete_async as *const (),         // 0x58
    delete_result as *const (),        // 0x60
    container_info as *const (),       // 0x68
    enumerate_containers as *const (), // 0x70
    unanswered::<15> as *const (),        // 0x78 by name prefix
    create_container as *const (),     // 0x80
    close_container as *const (),      // 0x88
    unanswered::<18> as *const (),        // 0x90 all blob info
    enumerate_blobs as *const (),      // 0x98 by name prefix
    read_blobs as *const (),           // 0xa0
    read_async as *const (),           // 0xa8
    read_result as *const (),          // 0xb0
    create_update as *const (),        // 0xb8
    close_update as *const (),         // 0xc0
    write_blob as *const (),           // 0xc8
    delete_blob as *const (),          // 0xd0
    unanswered::<27> as *const (),        // 0xd8 submit (blocking)
    submit_async as *const (),         // 0xe0
    submit_result as *const (),        // 0xe8
]);

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn block() -> AsyncBlock {
        AsyncBlock {
            queue: std::ptr::null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        }
    }

    static STEPS: AtomicU32 = AtomicU32::new(0);

    /// In a child process of the crash test, stops for good at the step
    /// `VICTORY_SAVE_STOP` names and says so.
    pub(super) fn crash_point() {
        let Ok(stop) = std::env::var("VICTORY_SAVE_STOP") else {
            return;
        };
        if stop.parse() == Ok(STEPS.fetch_add(1, Ordering::SeqCst) + 1) {
            println!("STOPPED");
            let _ = std::io::stdout().flush();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
    }

    /// The per-user quota and the host disk fail with their own errors.
    #[test]
    fn a_full_disk_is_not_the_quota() {
        let mb = 1 << 20;
        assert_eq!(no_room(2 * mb, 0, 0, mb), Some(OUT_OF_LOCAL_STORAGE));
        assert_eq!(no_room(2 * mb, 0, QUOTA - mb, 100 * mb), Some(QUOTA_EXCEEDED));
        // Replacing a blob of the same size fits a full quota.
        assert_eq!(no_room(mb, mb, QUOTA, 100 * mb), None);
        assert_eq!(no_room(mb, 0, 0, mb), None);
    }

    fn update(root: &Path, display: &str, changes: &[(&str, Option<&str>)]) -> HRESULT {
        Update {
            name: "Slot".into(),
            dir: container_dir(root, "Slot"),
            display: Some(display.into()),
            changes: changes
                .iter()
                .map(|(n, d)| (n.to_string(), d.map(|d| d.as_bytes().to_vec())))
                .collect(),
        }
        .submit()
    }

    /// The container `Slot`: display name and blobs.
    fn state(root: &Path) -> Option<(String, Vec<(String, String)>)> {
        let c = Provider { root: root.into() }.container("Slot");
        let display = current_named(&c.dir, "Slot").unwrap()?.display;
        let blobs = read(&c, None).unwrap();
        let text = |(n, d): (String, Vec<u8>)| (n, String::from_utf8(d).unwrap());
        Some((display, blobs.into_iter().map(text).collect()))
    }

    fn old_state() -> Option<(String, Vec<(String, String)>)> {
        Some(("one".into(), vec![("a".into(), "old a".into()), ("b".into(), "old b".into())]))
    }

    fn folder_reports(path: &Path) -> Vec<String> {
        FOLDER_REPORTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(reported_path, _)| reported_path == path)
            .map(|(_, text)| text.clone())
            .collect()
    }

    #[test]
    fn folder_report_repeats_after_the_text_changes_away_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let calls = std::cell::Cell::new(0);
        for text in ["A", "B", "A"] {
            report_folder_once(dir.path(), text.into(), || calls.set(calls.get() + 1));
        }
        assert_eq!(calls.get(), 3);
        assert_eq!(folder_reports(dir.path()), ["A", "B", "A"]);
    }

    #[test]
    fn unreadable_versioned_container_is_reported_without_hiding_good_saves() {
        let saves = tempfile::tempdir().unwrap();
        let root = saves.path().join(format!("{:016X}", xuser::XUID)).join(file_name("scid"));
        std::fs::create_dir_all(&root).unwrap();

        let good = container_dir(&root, "Good");
        commit(&good, 1, "Good", "display", &[("blob", Source::Data(b"saved"))]).unwrap();

        let broken = container_dir(&root, "Broken");
        let version = broken.join("v1");
        std::fs::create_dir_all(&version).unwrap();
        std::fs::write(version.join(MANIFEST), b"truncated manifest").unwrap();
        std::fs::write(version.join("0"), b"preserve these bytes").unwrap();
        let snapshot = || {
            let mut files = Vec::new();
            let mut dirs = vec![broken.clone()];
            while let Some(dir) = dirs.pop() {
                for entry in std::fs::read_dir(dir).unwrap().flatten() {
                    if entry.file_type().unwrap().is_dir() {
                        dirs.push(entry.path());
                    } else {
                        files.push((entry.path(), std::fs::read(entry.path()).unwrap()));
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot();
        let provider = Provider::open(saves.path(), Some("scid")).unwrap();
        let reports = folder_reports(&broken);
        assert_eq!(reports.len(), 1);
        assert_eq!(containers(&provider.root), [("Good".into(), good.clone())]);
        assert_eq!(
            read(&provider.container("Good"), None).unwrap(),
            [("blob".into(), b"saved".to_vec())]
        );
        assert_eq!(used_bytes(&provider.root), 5);
        assert!(remaining(&provider.root) <= QUOTA - 5);
        assert_eq!(folder_reports(&broken).len(), 1);
        assert_eq!(snapshot(), before);

        // A second read failure at this path has different text and must be reported too.
        let manifest = version.join(MANIFEST);
        std::fs::remove_file(&manifest).unwrap();
        std::fs::create_dir(&manifest).unwrap();
        let after_second_failure = snapshot();
        static BLOB_SEEN: AtomicBool = AtomicBool::new(false);
        extern "system" fn saw_blob(_: *const BlobInfo, _: *mut c_void) -> bool {
            BLOB_SEEN.store(true, Ordering::Relaxed);
            true
        }
        let broken_container = provider.container("Broken");
        BLOB_SEEN.store(false, Ordering::Relaxed);
        // S_OK with no blobs is the current behavior for an unreadable container, not a contract.
        assert_eq!(
            enumerate_blobs(
                std::ptr::null(),
                &broken_container,
                std::ptr::null(),
                std::ptr::null_mut(),
                Some(saw_blob),
            ),
            S_OK
        );
        assert!(!BLOB_SEEN.load(Ordering::Relaxed));
        let reports = folder_reports(&broken);
        assert_eq!(reports.len(), 2);
        assert_ne!(reports[0], reports[1]);
        BLOB_SEEN.store(false, Ordering::Relaxed);
        assert_eq!(
            enumerate_blobs(
                std::ptr::null(),
                &broken_container,
                std::ptr::null(),
                std::ptr::null_mut(),
                Some(saw_blob),
            ),
            S_OK
        );
        assert!(!BLOB_SEEN.load(Ordering::Relaxed));
        assert_eq!(folder_reports(&broken).len(), 2);
        assert_eq!(containers(&provider.root), [("Good".into(), good.clone())]);
        assert_eq!(folder_reports(&broken).len(), 2);

        let update = Update {
            name: "Broken".into(),
            dir: broken.clone(),
            display: Some("replacement".into()),
            changes: vec![("blob".into(), Some(b"new data".to_vec()))],
        };
        assert_eq!(update.submit(), NO_ACCESS);
        assert_eq!(snapshot(), after_second_failure);
        assert_eq!(folder_reports(&broken).len(), 2);
    }

    /// Run by the crash test in a child process; does nothing otherwise.
    #[test]
    fn crash_child() {
        let (Ok(root), Ok(op)) = (std::env::var("VICTORY_SAVE_CHILD"), std::env::var("VICTORY_SAVE_OP")) else {
            return;
        };
        let root = PathBuf::from(root);
        let hr = if op == "update" {
            update(&root, "two", &[("a", Some("new a")), ("b", None), ("c", Some("new c"))])
        } else {
            delete(&root, "Slot")
        };
        assert_eq!(hr, S_OK);
        println!("FINISHED");
    }

    /// Kills a process in the middle of an update (and of a deletion) at
    /// every step: what is left is the whole old container or the whole
    /// new one.
    #[test]
    fn a_kill_at_any_step_leaves_old_or_new() {
        let new = Some(("two".into(), vec![("a".into(), "new a".into()), ("c".into(), "new c".into())]));
        for (op, after) in [("update", new), ("delete", None)] {
            let mut seen = (0, 0);
            for stop in 1.. {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                assert_eq!(update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]), S_OK);
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "modules::xgamesave::tests::crash_child", "--nocapture"])
                    .args(["--test-threads=1"])
                    .env("VICTORY_SAVE_CHILD", root)
                    .env("VICTORY_SAVE_OP", op)
                    .env("VICTORY_SAVE_STOP", stop.to_string())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let out = std::io::BufReader::new(child.stdout.take().unwrap());
                let mut finished = false;
                for line in out.lines() {
                    let line = line.unwrap();
                    if line.contains("STOPPED") {
                        break;
                    }
                    finished |= line.contains("FINISHED");
                }
                let _ = child.kill();
                child.wait().unwrap();
                let left = state(root);
                if left == old_state() {
                    seen.0 += 1;
                } else {
                    assert_eq!(left, after, "{op}, killed at step {stop}");
                    seen.1 += 1;
                }
                if finished {
                    break;
                }
            }
            assert!(seen.0 > 0 && seen.1 > 1, "{op}: {seen:?}");
        }
    }

    /// A kept blob that cannot be hard-linked is copied into the new version with its exact bytes.
    /// The failure is injected, so this runs on any filesystem (no NTFS 1024-link limit needed).
    #[test]
    fn a_kept_blob_that_cannot_be_linked_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]), S_OK);
        let old_b = container_dir(root, "Slot").join("v1").join("1");

        super::FAIL_LINK.with(|f| f.set(true));
        assert_eq!(update(root, "two", &[("a", Some("new a"))]), S_OK);
        super::FAIL_LINK.with(|f| f.set(false));

        let want = ("two".into(), vec![("a".into(), "new a".into()), ("b".into(), "old b".into())]);
        assert_eq!(state(root), Some(want));
        assert!(!old_b.exists());
        let copied = container_dir(root, "Slot").join("v2").join("1");
        assert_eq!(std::fs::read(&copied).unwrap(), b"old b");
    }

    #[test]
    fn names_are_exact() {
        for name in ["Save_1", "slot/2", "a.b c%", "\u{e9}t\u{e9}"] {
            let file = file_name(name);
            assert!(!file.contains(['.', '/', ' ']), "{file}");
        }
        for good in ["Profile/Slot_1", "a/b/Save-2.sav", "x", &"a".repeat(256)] {
            assert!(valid_container(good), "{good}");
        }
        for bad in ["a b", "", "a/", "a.", "a..b", "a.b/c", "a-b/c", &"a".repeat(257)] {
            assert!(!valid_container(bad), "{bad}");
        }

        // Containers and blobs differing only in case, reserved device
        // names, characters the host forbids, long names: all distinct.
        let dir = tempfile::tempdir().unwrap();
        let p = Provider { root: dir.path().into() };
        let long = "n".repeat(300);
        let blobs = ["A", "a", "CON", "nul.txt", "x/y:z*?\"<>|", long.as_str(), "end. "];
        for container in ["Save", "save", "SAVE/CON.x"] {
            let c = p.container(container);
            let u = Update {
                name: c.name.clone(),
                dir: c.dir.clone(),
                display: None,
                changes: blobs
                    .iter()
                    .map(|b| (b.to_string(), Some(format!("{container}:{b}").into_bytes())))
                    .collect(),
            };
            assert_eq!(u.submit(), S_OK, "{container}");
        }
        let _saves = saves_lock();
        let names: Vec<String> = containers(dir.path()).into_iter().map(|c| c.0).collect();
        drop(_saves);
        assert_eq!(names, ["SAVE/CON.x", "Save", "save"]);
        for container in ["Save", "save", "SAVE/CON.x"] {
            let read = read(&p.container(container), None).unwrap();
            let mut expected: Vec<_> = blobs
                .iter()
                .map(|b| (b.to_string(), format!("{container}:{b}").into_bytes()))
                .collect();
            expected.sort();
            assert_eq!(read, expected, "{container}");
        }
    }

    /// A folder that is not a `name~hash` container (one a user made, or one
    /// in an older layout) is never converted, written or removed (#78).
    #[test]
    fn a_folder_that_is_not_a_container_is_left_alone() {
        let saves = tempfile::tempdir().unwrap();
        let root = saves.path().join(format!("{:016X}", xuser::XUID)).join("scid");
        let backup = root.join("backup");
        std::fs::create_dir_all(backup.join("inner")).unwrap();
        std::fs::write(backup.join("inner").join("copy"), b"inner copy").unwrap();
        std::fs::write(backup.join("notes.txt"), b"notes").unwrap();
        std::fs::write(backup.join("readme"), b"readme").unwrap();
        let old = root.join("Player");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("Save%20Game%20Data"), b"data").unwrap();
        std::fs::write(old.join("Save%20Game%20Header"), b"header").unwrap();
        std::fs::write(old.join(".display"), b"Chapter 1").unwrap();
        // A user's folder whose name ends in `.gone`: only `delete`'s `name~hash.gone` is removed.
        let user_gone = root.join("old.gone");
        std::fs::create_dir_all(&user_gone).unwrap();
        std::fs::write(user_gone.join("keep"), b"keep").unwrap();
        // One real container, `Slot` (the helper's name; "real" is its display name).
        assert_eq!(update(&root, "real", &[("a", Some("kept"))]), S_OK);
        let files = |dir: &Path| {
            let mut out = Vec::new();
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).unwrap().flatten() {
                    if e.path().is_dir() {
                        stack.push(e.path());
                    } else {
                        out.push((e.path(), std::fs::read(e.path()).unwrap()));
                    }
                }
            }
            out.sort();
            out
        };
        let entries = |dir: &Path| {
            let mut out: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name()).collect();
            out.sort();
            out
        };
        let (backup_files, old_files, gone_files) = (files(&backup), files(&old), files(&user_gone));
        let root_entries = entries(&root);

        let p = Provider::open(saves.path(), Some("scid")).unwrap();
        for _ in 0..2 {
            let _saves = saves_lock();
            let names: Vec<String> = containers(&p.root).into_iter().map(|c| c.0).collect();
            assert_eq!(names, ["Slot"]);
        }
        assert_eq!(
            (files(&backup), files(&old), files(&user_gone), entries(&root)),
            (backup_files.clone(), old_files.clone(), gone_files.clone(), root_entries.clone())
        );
        assert_eq!(read(&p.container("Player"), None), Err(BLOB_NOT_FOUND));

        // A new container under the old folder's name lives beside it.
        let c = p.container("Player");
        let u = Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: None,
            changes: vec![("Save Game Data".into(), Some(b"new".to_vec()))],
        };
        assert_eq!(u.submit(), S_OK);
        let p = Provider::open(saves.path(), Some("scid")).unwrap();
        let _saves = saves_lock();
        let names: Vec<String> = containers(&p.root).into_iter().map(|c| c.0).collect();
        drop(_saves);
        assert_eq!(names, ["Player", "Slot"]);
        assert_eq!(read(&p.container("Player"), None).unwrap(), [("Save Game Data".into(), b"new".to_vec())]);
        assert_eq!((files(&backup), files(&old), files(&user_gone)), (backup_files, old_files, gone_files));
        let added: Vec<_> = entries(&root).into_iter().filter(|e| !root_entries.contains(e)).collect();
        assert_eq!(added, [c.dir.file_name().unwrap().to_owned()], "exactly the new container's folder");
        assert_eq!(entries(&root).len(), root_entries.len() + 1);
    }

    #[test]
    fn foreign_tilde_folders_and_wrong_hashes_are_left_untouched() {
        let saves = tempfile::tempdir().unwrap();
        let root = saves.path().join(format!("{:016X}", xuser::XUID)).join("scid");
        std::fs::create_dir_all(&root).unwrap();

        let real = container_dir(&root, "Slot");
        commit(&real, 1, "Slot", "real", &[("blob", Source::Data(b"real save"))]).unwrap();
        let old_gone = container_dir(&root, "Old").with_extension("gone");
        let old_version = old_gone.join("v1");
        std::fs::create_dir_all(&old_version).unwrap();
        std::fs::write(old_version.join(MANIFEST), manifest("Old", "set aside", &["blob"])).unwrap();
        std::fs::write(old_version.join("0"), b"canonical set-aside save").unwrap();

        let player = container_dir(&root, "Player");
        let player_copy = player.with_file_name(format!(
            "{} - Copy",
            player.file_name().unwrap().to_string_lossy()
        ));
        let foreign = [
            (player_copy, "Player", true),
            (root.join("saves~2026"), "saves", false),
            (root.join("saves~2026.gone"), "saves", true),
            (root.join("Slot~0000000000000000"), "Slot", true),
            (root.join("Slot~0000000000000000.gone"), "Slot", true),
            (root.join("saves~2027.gone"), "saves", false),
            (container_dir(&root, "First"), "First", true),
        ];
        for (dir, name, has_manifest) in &foreign {
            for number in [1, 2] {
                let version = dir.join(format!("v{number}"));
                std::fs::create_dir_all(&version).unwrap();
                if *has_manifest {
                    std::fs::write(
                        version.join(MANIFEST),
                        manifest(name, "foreign", &["blob"]),
                    )
                    .unwrap();
                }
                std::fs::write(version.join("0"), format!("{name} version {number}").into_bytes()).unwrap();
            }
            let unfinished = dir.join("v3.new");
            std::fs::create_dir_all(&unfinished).unwrap();
            if *has_manifest {
                std::fs::write(unfinished.join("manifest"), b"unfinished manifest").unwrap();
            }
            std::fs::write(unfinished.join("0"), b"unfinished blob").unwrap();
        }
        let mixed_versions = &foreign[6].0;
        std::fs::write(
            mixed_versions.join("v2").join(MANIFEST),
            manifest("Other", "foreign newest version", &["blob"]),
        )
        .unwrap();

        let snapshot = || {
            let mut files = Vec::new();
            for (dir, _, _) in &foreign {
                if !dir.exists() {
                    continue;
                }
                let mut stack = vec![dir.clone()];
                while let Some(current) = stack.pop() {
                    for entry in std::fs::read_dir(current).unwrap().flatten() {
                        if entry.file_type().unwrap().is_dir() {
                            stack.push(entry.path());
                        } else {
                            files.push((entry.path(), std::fs::read(entry.path()).unwrap()));
                        }
                    }
                }
            }
            files.sort();
            files
        };
        let before = snapshot();

        let provider = Provider::open(saves.path(), Some("scid")).unwrap();
        assert!(!old_gone.exists(), "canonical set-aside folder was not removed");
        assert_eq!(snapshot(), before);
        assert_eq!(containers(&provider.root), [("Slot".into(), real.clone())]);
        assert_eq!(snapshot(), before);
        let foreign_warning = "not a game save container of this build; left untouched";
        for (path, _, _) in &foreign {
            let reports = folder_reports(path);
            assert_eq!(reports.len(), 1);
            if path == mixed_versions {
                assert!(reports[0].contains("manifest names container \"Other\""));
            } else if path == &foreign[3].0 || path == &foreign[4].0 {
                assert!(reports[0].contains("manifest names container \"Slot\""));
            } else {
                assert_eq!(reports, [foreign_warning]);
            }
        }

        let update = Update {
            name: "Slot".into(),
            dir: real.clone(),
            display: None,
            changes: vec![("next".into(), Some(b"after".to_vec()))],
        };
        assert_eq!(update.submit(), S_OK);
        assert_eq!(snapshot(), before);
        for (path, _, _) in &foreign {
            assert_eq!(folder_reports(path).len(), 1);
        }
    }

    #[test]
    fn container_folder_shape_matches_writer_and_rejects_near_misses() {
        let root = tempfile::tempdir().unwrap();
        let long_name = "a".repeat(256);
        let cut_inside_escape = format!("{}/b", "a".repeat(98));
        let names = [
            "x".to_owned(),
            "Profile/Slot_1".to_owned(),
            "a/b/Save-2.sav".to_owned(),
            long_name,
            cut_inside_escape,
        ];
        for name in &names {
            let dir = container_dir(root.path(), name);
            let leaf = dir.file_name().unwrap().to_str().unwrap();
            assert!(
                container_folder_shape(leaf),
                "writer produced invalid folder shape: {leaf}"
            );
            assert_eq!(
                Update {
                    name: name.clone(),
                    dir,
                    display: None,
                    changes: vec![("blob".into(), Some(b"data".to_vec()))],
                }
                .submit(),
                S_OK,
            );
        }
        let listed: Vec<_> = containers(root.path())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let mut expected = names.to_vec();
        expected.sort();
        assert_eq!(listed, expected, "writer-created containers were not listed");

        let prefix_101 = "a".repeat(101);
        let near_misses = [
            "~0123456789abcdef".to_owned(),
            format!("{prefix_101}~0123456789abcdef"),
            "a b~0123456789abcdef".to_owned(),
            "a.b~0123456789abcdef".to_owned(),
            "x~0123456789ABCDEF".to_owned(),
            "x~0123456789abcde".to_owned(),
            "x~0123456789abcdef0".to_owned(),
            "x~0123456789abcdeg".to_owned(),
        ];
        for file in near_misses {
            assert!(
                !container_folder_shape(&file),
                "accepted near-miss folder: {file}"
            );
        }
    }

    #[test]
    fn containers_leave_near_miss_folders_unlisted_and_untouched() {
        let saves = tempfile::tempdir().unwrap();
        let root = saves.path().join(format!("{:016X}", xuser::XUID)).join("scid");
        std::fs::create_dir_all(&root).unwrap();
        let real = container_dir(&root, "Slot");
        commit(&real, 1, "Slot", "real", &[("blob", Source::Data(b"saved"))]).unwrap();

        let prefix_101 = "a".repeat(101);
        let near_misses = [
            "~0123456789abcdef".to_owned(),
            format!("{prefix_101}~0123456789abcdef"),
            "a b~0123456789abcdef".to_owned(),
            "a.b~0123456789abcdef".to_owned(),
            "x~0123456789ABCDEF".to_owned(),
            "x~0123456789abcde".to_owned(),
            "x~0123456789abcdef0".to_owned(),
            "x~0123456789abcdeg".to_owned(),
        ];
        for file in &near_misses {
            let version = root.join(file).join("v1");
            std::fs::create_dir_all(&version).unwrap();
            std::fs::write(
                version.join(MANIFEST),
                manifest("Near", "foreign", &["blob"]),
            )
            .unwrap();
            std::fs::write(version.join("0"), b"preserve").unwrap();
        }
        let snapshot = || {
            near_misses
                .iter()
                .map(|file| {
                    let version = root.join(file).join("v1");
                    (
                        std::fs::read(version.join(MANIFEST)).unwrap(),
                        std::fs::read(version.join("0")).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let before = snapshot();
        let provider = Provider::open(saves.path(), Some("scid")).unwrap();
        assert_eq!(containers(&provider.root), [("Slot".into(), real)]);
        assert_eq!(snapshot(), before, "a near-miss folder was changed");
        for file in &near_misses {
            assert_eq!(
                folder_reports(&root.join(file)).len(),
                1,
                "near-miss not named once: {file}"
            );
        }
    }

    /// An empty configuration id names none. As a folder name it would be
    /// the folder every configuration lives in, so it is the default
    /// configuration's folder instead, and other configurations' saves stay
    /// out of its listing and untouched.
    #[test]
    fn an_empty_configuration_id_is_the_default_one() {
        let saves = tempfile::tempdir().unwrap();
        let scid = Provider::open(saves.path(), Some("scid")).unwrap();
        assert_eq!(update(&scid.root, "one", &[("a", Some("kept"))]), S_OK);
        let kept = Some(("one".into(), vec![("a".into(), "kept".into())]));
        assert_eq!(state(&scid.root), kept);

        let empty = Provider::open(saves.path(), Some("")).unwrap();
        assert!(scid.root.is_dir(), "another configuration's saves are gone");
        assert_eq!(state(&scid.root), kept);
        let default = Provider::open(saves.path(), None).unwrap();
        assert_eq!(empty.root, default.root);

        // Named configurations stay apart, from it and from each other.
        assert_ne!(empty.root, scid.root);
        assert_eq!(state(&empty.root), None);
        let other = Provider::open(saves.path(), Some("other")).unwrap();
        assert_eq!(state(&other.root), None);
        assert_eq!(state(&scid.root), kept);
    }

    #[test]
    fn saves_persist_across_providers() {
        let this: This = &OBJECT;
        let saves = tempfile::tempdir().unwrap();
        let provider = give(Provider::open(saves.path(), Some("scid")).unwrap());

        // Write two blobs through an update.
        let mut container = std::ptr::null_mut();
        type Create = extern "system" fn(
            This,
            *const Provider,
            *const c_char,
            *mut *mut Container,
        ) -> HRESULT;
        let create = method::<Create>(&OBJECT, 0x80);
        assert_eq!(
            create(this, provider, c"bad name".as_ptr(), &mut container),
            INVALID_CONTAINER_NAME
        );
        assert_eq!(
            create(this, provider, c"Slot_1".as_ptr(), &mut container),
            S_OK
        );
        let mut update = std::ptr::null_mut();
        type Update_ =
            extern "system" fn(This, *const Container, *const c_char, *mut *mut Update) -> HRESULT;
        assert_eq!(
            method::<Update_>(&OBJECT, 0xb8)(this, container, c"Chapter 1".as_ptr(), &mut update),
            S_OK
        );
        type Write =
            extern "system" fn(This, *mut Update, *const c_char, *const u8, usize) -> HRESULT;
        let write = method::<Write>(&OBJECT, 0xc8);
        assert_eq!(
            write(this, update, c"world".as_ptr(), b"hello".as_ptr(), 5),
            S_OK
        );
        assert_eq!(
            write(this, update, c"player.dat".as_ptr(), b"xy".as_ptr(), 2),
            S_OK
        );
        assert_eq!(
            write(this, update, c"gone".as_ptr(), b"z".as_ptr(), 1),
            S_OK
        );
        type Delete = extern "system" fn(This, *mut Update, *const c_char) -> HRESULT;
        assert_eq!(method::<Delete>(&OBJECT, 0xd0)(this, update, c"gone".as_ptr()), S_OK);
        type Submit = extern "system" fn(This, *const Update, *mut AsyncBlock) -> HRESULT;
        let mut b = block();
        assert_eq!(method::<Submit>(&OBJECT, 0xe0)(this, update, &mut b), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut b, true), S_OK);
        close_update(this, update);
        close_container(this, container);
        close_provider(this, provider);

        // A new provider sees the container and reads both blobs back.
        let provider = give(Provider::open(saves.path(), Some("scid")).unwrap());
        extern "system" fn seen(info: *const ContainerInfo, context: *mut c_void) -> bool {
            // SAFETY: valid during the callback; the context is the test's vector.
            let (info, out) = unsafe {
                (
                    &*info,
                    &mut *context.cast::<Vec<(String, String, u32, u64)>>(),
                )
            };
            out.push((
                text(info.name).unwrap(),
                text(info.display_name).unwrap(),
                info.blob_count,
                info.total_size,
            ));
            true
        }
        let mut found: Vec<(String, String, u32, u64)> = Vec::new();
        let context = (&raw mut found).cast();
        assert_eq!(
            enumerate_containers(this, provider, context, Some(seen)),
            S_OK
        );
        assert_eq!(found, [("Slot_1".into(), "Chapter 1".into(), 2, 7)]);

        let mut container = std::ptr::null_mut();
        assert_eq!(
            create_container(this, provider, c"Slot_1".as_ptr(), &mut container),
            S_OK
        );
        let mut b = block();
        let wanted = [c"world".as_ptr(), c"player.dat".as_ptr()];
        assert_eq!(
            read_async(this, container, wanted.as_ptr(), 2, &mut b),
            S_OK
        );
        assert_eq!(xasync::XAsyncGetStatus(&mut b, true), S_OK);
        let mut size = 0;
        assert_eq!(xasync::XAsyncGetResultSize(&mut b, &mut size), S_OK);
        assert_eq!(
            size,
            2 * BLOB + "world\0hello".len() + "player.dat\0xy".len()
        );
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let mut count = 0;
        assert_eq!(
            read_result(this, &mut b, 8, buffer.as_mut_ptr().cast(), &mut count),
            BUFFER_TOO_SMALL
        );
        assert_eq!(
            read_result(this, &mut b, size, buffer.as_mut_ptr().cast(), &mut count),
            S_OK
        );
        assert_eq!(count, 2);
        let blob = |i: usize| {
            // SAFETY: the layout the call wrote.
            unsafe {
                let entry = buffer.as_ptr().cast::<u8>().add(i * BLOB);
                let name = text(entry.cast::<*const c_char>().read_unaligned()).unwrap();
                let len = entry.add(8).cast::<u32>().read_unaligned() as usize;
                let data = std::slice::from_raw_parts(
                    entry.add(16).cast::<*const u8>().read_unaligned(),
                    len,
                );
                (name, data.to_vec())
            }
        };
        assert_eq!(blob(0), ("world".into(), b"hello".to_vec()));
        assert_eq!(blob(1), ("player.dat".into(), b"xy".to_vec()));

        let missing = [c"nothing".as_ptr()];
        let mut one = 1;
        let mut small = [0u8; 8];
        let read_now = method::<
            extern "system" fn(
                This,
                *const Container,
                *const *const c_char,
                *mut u32,
                usize,
                *mut u8,
            ) -> HRESULT,
        >(&OBJECT, 0xa0);
        assert_eq!(
            read_now(
                this,
                container,
                missing.as_ptr(),
                &mut one,
                8,
                small.as_mut_ptr()
            ),
            BLOB_NOT_FOUND
        );
        assert_eq!(
            read_now(
                this,
                container,
                wanted.as_ptr(),
                &mut 2,
                8,
                small.as_mut_ptr()
            ),
            BUFFER_TOO_SMALL
        );

        // Quota counts the blobs; deleting the container frees it.
        let mut b = block();
        assert_eq!(quota_async(this, provider, &mut b), S_OK);
        let mut left = 0i64;
        assert_eq!(quota_result(this, &mut b, &mut left), S_OK);
        assert!(left as u64 <= QUOTA - 7);
        let mut b = block();
        assert_eq!(
            delete_async(this, provider, c"Slot_1".as_ptr(), &mut b),
            S_OK
        );
        assert_eq!(delete_result(this, &mut b), S_OK);
        found.clear();
        let context = (&raw mut found).cast();
        assert_eq!(
            enumerate_containers(this, provider, context, Some(seen)),
            S_OK
        );
        assert!(found.is_empty());
        close_container(this, container);
        close_provider(this, provider);
    }

    /// Only `v<N>` as `commit` writes it is a version: `v01` and the like
    /// are neither read, counted nor removed (#870).
    #[test]
    fn a_noncanonical_folder_does_not_remove_a_committed_save() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]), S_OK);
        let slot = container_dir(root, "Slot");
        for stray in ["v01", "v001", "v+1", "v0", "v02"] {
            std::fs::create_dir(slot.join(stray)).unwrap();
        }
        assert_eq!(state(root), old_state());
        assert!(slot.join("v1").is_dir());
        for stray in ["v01", "v001", "v+1", "v0", "v02"] {
            assert!(slot.join(stray).exists(), "{stray} was removed");
        }
    }

    /// A newer version folder that does not read (an empty folder, a file,
    /// a broken manifest) neither hides the committed save, nor removes it,
    /// nor blocks the next update, which goes above it.
    #[test]
    fn an_unreadable_newer_version_does_not_cost_the_save() {
        type Make = fn(&Path);
        let strays: [(&str, Make); 3] = [
            ("empty folder", |p| std::fs::create_dir(p).unwrap()),
            ("file", |p| std::fs::write(p, b"not a version").unwrap()),
            ("broken manifest", |p| {
                std::fs::create_dir(p).unwrap();
                std::fs::write(p.join(MANIFEST), [9, 0, 0, 0, b'x']).unwrap();
            }),
        ];
        for (what, make) in strays {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            assert_eq!(update(root, "one", &[("a", Some("old a")), ("b", Some("old b"))]), S_OK);
            let slot = container_dir(root, "Slot");
            make(&slot.join("v2"));

            assert_eq!(state(root), old_state(), "{what}: read");
            assert!(slot.join("v1").is_dir(), "{what}: v1 was removed");

            assert_eq!(update(root, "two", &[("a", Some("new a"))]), S_OK, "{what}: update");
            let blobs = vec![("a".into(), "new a".into()), ("b".into(), "old b".into())];
            let after = Some(("two".into(), blobs));
            assert_eq!(state(root), after, "{what}: after the update");
            assert!(slot.join("v3").is_dir(), "{what}: the update did not go above v2");
            // Read again: the new version stays the container.
            assert_eq!(state(root), after, "{what}: second read");
        }
    }

    /// With no readable version at all, reads and updates fail and nothing
    /// is removed.
    #[test]
    fn no_readable_version_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(update(root, "one", &[("a", Some("old a"))]), S_OK);
        let slot = container_dir(root, "Slot");
        std::fs::write(slot.join("v1").join(MANIFEST), [1, 2, 3]).unwrap();
        let c = Provider { root: root.into() }.container("Slot");
        assert_eq!(read(&c, None).err(), Some(NO_ACCESS));
        assert_eq!(update(root, "two", &[("a", Some("new a"))]), NO_ACCESS);
        assert!(slot.join("v1").join("0").is_file());
        assert!(!slot.join("v2").exists());
    }

    /// Once an async call is completed the block is the title's again: it may
    /// take the result on another thread and reuse the block before our call
    /// returns. A completion routine that runs at once (an immediate
    /// completion port) stands in for that and writes a stale queue handle
    /// into the block, as a reused block held in a run that crashed in
    /// `queue_of` (2026-12-01). The save log must have read the queue before.
    #[test]
    fn the_save_log_reads_the_queue_before_completing() {
        extern "system" fn reuse(block: *mut AsyncBlock) {
            // SAFETY: the test's block, alive for the whole call; xasync took
            // its queue when the call began and does not read it again.
            unsafe { (*block).queue = 0x1400 as *const xasync::Queue };
        }
        let mut queue = std::ptr::null();
        // Work and completion ports both immediate (mode 3).
        assert_eq!(xasync::XTaskQueueCreate(3, 3, &mut queue), S_OK);
        let mut b = AsyncBlock { queue, callback: Some(reuse), ..block() };
        let hr = quota_async(std::ptr::null(), std::ptr::null(), &mut b);
        assert_eq!(hr, S_OK);
        // The routine ran inside the call, and the call is still here.
        assert_eq!(b.queue, 0x1400 as *const xasync::Queue);
        xasync::XTaskQueueCloseHandle(queue);
    }
}
