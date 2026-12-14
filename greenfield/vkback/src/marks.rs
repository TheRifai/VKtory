//! What a built mark (premake.rs) stands for, so that a mark is never believed where the driver no longer has the
//! pipeline: the name the marks of this run are read and written under ([`of_run`]). It changes with
//! - the device and the driver (`pipejob::driver_id`),
//! - the folder of Mesa's disk cache and a random name kept in it ([`token`]): a folder that was emptied has lost the
//!   name, gets a new one, and the marks made for the old one are no longer read,
//! - the recipe: the code that turns a recorded pipeline into what the driver is given (build.rs `RECIPE`, its source
//!   without comments and tests), the rectangle tool's build, and the variables that change what is given or what the driver makes of it
//!   ([`VARIABLES`]) or the kind of folder Mesa uses.
//!
//! Marks under a name that is not used any more stay in the translations database until that goes (`vk-store gc`).
//! Not seen here: a folder that lost some of its entries (Mesa drops old ones at its size limit), and the last builds of a run
//! that was killed before Mesa's own thread had written them; nor a pipeline that came from our
//! own cache file (`pipejob::cache_path`) and is in no Mesa folder, once that file goes. Each costs a compile at the first draw.
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Variables that change what the driver is given for the same recorded pipeline (`VKB_`), or what it makes
/// and stores of it (RADV hashes its own switches into its cache keys), or in which kind of folder (`MESA_DISK_CACHE_`).
const VARIABLES: [&str; 9] = [
    "VKB_NO_D16S8",
    "VKB_MSDEBUG",
    "VKB_VALDUMP",
    "RADV_DEBUG",
    "RADV_PERFTEST",
    "ACO_DEBUG",
    "MESA_DISK_CACHE_MULTI_FILE",
    "MESA_DISK_CACHE_DATABASE",
    "MESA_DISK_CACHE_SINGLE_FILE",
];

/// The file in Mesa's folder that holds the folder's name.
const TOKEN: &str = "vkback-marks";

/// Every variable [`scope`] asks for, as this process has it.
fn environment() -> [(&'static str, Option<OsString>); 13] {
    [
        ("MESA_SHADER_CACHE_DISABLE", std::env::var_os("MESA_SHADER_CACHE_DISABLE")),
        ("MESA_SHADER_CACHE_DIR", std::env::var_os("MESA_SHADER_CACHE_DIR")),
        ("XDG_CACHE_HOME", std::env::var_os("XDG_CACHE_HOME")),
        ("HOME", std::env::var_os("HOME")),
        ("VKB_NO_D16S8", std::env::var_os("VKB_NO_D16S8")),
        ("VKB_MSDEBUG", std::env::var_os("VKB_MSDEBUG")),
        ("VKB_VALDUMP", std::env::var_os("VKB_VALDUMP")),
        ("RADV_DEBUG", std::env::var_os("RADV_DEBUG")),
        ("RADV_PERFTEST", std::env::var_os("RADV_PERFTEST")),
        ("ACO_DEBUG", std::env::var_os("ACO_DEBUG")),
        ("MESA_DISK_CACHE_MULTI_FILE", std::env::var_os("MESA_DISK_CACHE_MULTI_FILE")),
        ("MESA_DISK_CACHE_DATABASE", std::env::var_os("MESA_DISK_CACHE_DATABASE")),
        ("MESA_DISK_CACHE_SINGLE_FILE", std::env::var_os("MESA_DISK_CACHE_SINGLE_FILE")),
    ]
}

/// [`scope`] for this process.
pub fn of_run(driver: &str, rect_tool: &str) -> Result<String, String> {
    let env = environment();
    scope(driver, rect_tool, |name| env.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.clone()))
}

/// The name of this run's marks, or why it can have none: nothing would keep the builds (Mesa's disk cache is off), or
/// the folder cannot be named. `rect_tool`: the build of the tool that writes the rectangle stage
/// (`shader::Tools::rect_tool`), the one shader the translations database's name does not cover.
fn scope(driver: &str, rect_tool: &str, var: impl Fn(&str) -> Option<OsString>) -> Result<String, String> {
    // (Mesa has more words for yes; what is not plainly no counts as off.)
    if var("MESA_SHADER_CACHE_DISABLE").is_some_and(|v| !v.is_empty() && v != "0" && v != "false") {
        return Err("Mesa's disk cache is off (MESA_SHADER_CACHE_DISABLE)".into());
    }
    // As Mesa finds it (util/disk_cache_os.c).
    let base = var("MESA_SHADER_CACHE_DIR")
        .or_else(|| var("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| var("HOME").map(|h| Path::new(&h).join(".cache")))
        .ok_or("no folder for Mesa's disk cache (HOME is not set)")?;
    let mut h = blake3::Hasher::new();
    let mut part = |b: &[u8]| {
        h.update(&(b.len() as u64).to_le_bytes());
        h.update(b);
    };
    part(base.as_os_str().as_encoded_bytes());
    for dir in mesa_folders(&base)? {
        part(dir.file_name().unwrap_or_default().as_encoded_bytes());
        part(token(&dir)?.as_bytes());
    }
    part(env!("VKBACK_RECIPE").as_bytes());
    part(rect_tool.as_bytes());
    for name in VARIABLES {
        part(var(name).unwrap_or_default().as_encoded_bytes());
    }
    Ok(format!("{driver}-{}", &h.finalize().to_hex()[..32]))
}

/// The cache folders under `base`, by name: one per kind of cache Mesa was built or told to use
/// (`mesa_shader_cache`, `.._db`, `.._sf`). Which one this run uses is Mesa's choice, so all count. None yet: the first
/// kind is made, or a run that fills a new folder would make marks for no folder.
fn mesa_folders(base: &Path) -> Result<Vec<PathBuf>, String> {
    let of = |e: std::io::Error| format!("{}: {e}", base.display());
    let first = base.join("mesa_shader_cache");
    let list = || -> std::io::Result<Vec<PathBuf>> {
        let mut v = vec![];
        for e in std::fs::read_dir(base)? {
            let p = e?.path();
            if p.file_name().and_then(OsStr::to_str).is_some_and(|n| n.starts_with("mesa_shader_cache")) && p.is_dir() {
                v.push(p);
            }
        }
        v.sort();
        Ok(v)
    };
    if let Ok(v) = list()
        && !v.is_empty()
    {
        return Ok(v);
    }
    std::fs::create_dir_all(&first).map_err(of)?;
    list().map_err(of)
}

/// The folder's random name, from its file; made if the folder has none (or a broken one).
fn token(dir: &Path) -> Result<String, String> {
    let path = dir.join(TOKEN);
    let of = |e: std::io::Error| format!("{}: {e}", path.display());
    let read = || std::fs::read_to_string(&path).ok().filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(t) = read() {
        return Ok(t);
    }
    let mut random = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").map_err(of)?, &mut random).map_err(of)?;
    let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
    // Whole or not there, and what is read back counts: another run may make one at the same time.
    let tmp = dir.join(format!("{TOKEN}.{}", std::process::id()));
    std::fs::write(&tmp, &name).and_then(|()| std::fs::rename(&tmp, &path)).map_err(of)?;
    read().ok_or_else(|| format!("{}: written, but not read back", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vkback-marks-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The scope of a run whose cache folder is `base`, with `more` variables set.
    fn at(base: &Path, more: &[(&str, &str)]) -> Result<String, String> {
        scope("1002-7550-aa", "tool", |n| if n == "MESA_SHADER_CACHE_DIR" { Some(base.into()) } else { more.iter().find(|(k, _)| *k == n).map(|(_, v)| v.into()) })
    }

    #[test]
    fn the_same_folder_keeps_its_marks() {
        let d = scratch("same");
        let first = at(&d, &[]).unwrap();
        assert!(first.starts_with("1002-7550-aa-"));
        std::fs::write(d.join("mesa_shader_cache").join("index"), b"mesa's own").unwrap();
        assert_eq!(at(&d, &[]).unwrap(), first);
        let of = |driver, tool| scope(driver, tool, |n| (n == "MESA_SHADER_CACHE_DIR").then(|| d.clone().into())).unwrap();
        assert_eq!(of("1002-7550-aa", "tool"), first);
        assert_ne!(of("1002-7550-bb", "tool"), first, "another driver");
        assert_ne!(of("1002-7550-aa", "tool 2"), first, "another rectangle tool");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The fault this is for: the marks said "built" after the folder was emptied.
    #[test]
    fn an_emptied_folder_loses_its_marks() {
        let d = scratch("emptied");
        let mesa = d.join("mesa_shader_cache_db");
        std::fs::create_dir(&mesa).unwrap();
        let full = at(&d, &[]).unwrap();
        assert!(!d.join("mesa_shader_cache").exists(), "a folder is made only where there is none");
        for e in std::fs::read_dir(&mesa).unwrap() {
            std::fs::remove_file(e.unwrap().path()).unwrap();
        }
        let emptied = at(&d, &[]).unwrap();
        assert_ne!(emptied, full);
        std::fs::remove_dir_all(&d).unwrap();
        let gone = at(&d, &[]).unwrap();
        assert!(gone != full && gone != emptied);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two folders never share marks, a copy of one with its name in it neither (the copy may be of any age).
    #[test]
    fn another_or_a_copied_folder_has_marks_of_its_own() {
        let (a, b) = (scratch("a"), scratch("b"));
        let first = at(&a, &[]).unwrap();
        std::fs::create_dir(b.join("mesa_shader_cache")).unwrap();
        std::fs::copy(a.join("mesa_shader_cache").join(TOKEN), b.join("mesa_shader_cache").join(TOKEN)).unwrap();
        assert_ne!(at(&b, &[]).unwrap(), first);
        assert_eq!(at(&a, &[]).unwrap(), first);
        let _ = (std::fs::remove_dir_all(&a), std::fs::remove_dir_all(&b));
    }

    #[test]
    fn a_variable_that_changes_the_pipelines_changes_the_marks() {
        let d = scratch("variables");
        let plain = at(&d, &[]).unwrap();
        let mut seen = vec![plain.clone()];
        for v in VARIABLES {
            seen.push(at(&d, &[(v, "x")]).unwrap());
        }
        let n = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), n, "each variable counts, by its name");
        assert_eq!(at(&d, &[("RADV_DEBUG", "")]).unwrap(), plain, "empty is not set");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A name left out of `environment` would count as never set.
    #[test]
    fn every_variable_asked_for_is_read() {
        let d = scratch("asked");
        let asked = std::cell::RefCell::new(std::collections::BTreeSet::new());
        for set in [vec!["MESA_SHADER_CACHE_DIR"], vec!["HOME"]] {
            let _ = scope("d", "tool", |n| {
                asked.borrow_mut().insert(n.to_owned());
                set.contains(&n).then(|| d.clone().into())
            });
        }
        let read: std::collections::BTreeSet<String> = environment().iter().map(|(n, _)| (*n).to_owned()).collect();
        assert_eq!(asked.into_inner(), read);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_marks_where_nothing_keeps_the_builds() {
        let d = scratch("off");
        for off in ["true", "1", "yes", "True"] {
            assert!(at(&d, &[("MESA_SHADER_CACHE_DISABLE", off)]).is_err());
        }
        for on in ["false", "0", ""] {
            assert!(at(&d, &[("MESA_SHADER_CACHE_DISABLE", on)]).is_ok());
        }
        // A folder that cannot be made or written.
        std::fs::write(d.join("file"), b"").unwrap();
        assert!(at(&d.join("file"), &[]).is_err());
        assert!(scope("d", "tool", |_| None).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
