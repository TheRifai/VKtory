//! What a built mark (premake.rs) stands for, so that a mark is never believed where the driver no longer has the
//! pipeline: the name the marks of this run are read and written under ([`of_run`]). It changes with
//! - the device and the driver (`pipejob::driver_id`),
//! - the folder of Mesa's disk cache and a random name kept in it ([`token`]): a folder that was emptied has lost the
//!   name, gets a new one, and the marks made for the old one are no longer read,
//! - the recipe: the code that turns a recorded pipeline into what the driver is given (build/recipe.rs: its source
//!   without comments and tests),
//! - the variables that change what is given or what the driver makes of it ([`part_of_the_name`]),
//! - the files Mesa reads the driver's options from ([`option_files`]).
//!
//! A run that keeps nothing, or whose pipelines are its own, has no marks: it neither reads nor writes any ([`NONE_WITH`]).
//!
//! Marks under a name that is not used any more stay in the translations database until that goes (`vk-store gc`).
//! Not seen here, each costs a compile at the first draw:
//! - a folder that lost some of its entries. Mesa drops the oldest at its size limit, which is 1 GB unless
//!   MESA_SHADER_CACHE_MAX_SIZE says more. One run with a smaller limit is enough: the limit has to be the same in
//!   every process that uses the folder;
//! - a folder put back from an older copy together with its name;
//! - a Mesa whose options are in another place than /usr/share and /etc (it is built in);
//! - the program's name, and the application and engine names vkback gives the driver: a rule in an options file can be
//!   for one of them. They are the same in every run of the title; a program renamed, or a name changed in vkback, keeps
//!   its old marks;
//! - VK_ENABLE_PIPELINE_CACHE=0: the driver then looks nothing up on the disk, at a build ahead or at a draw.
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(test)]
#[path = "../build/recipe.rs"]
mod recipe;
// The token lexer, once for the crate's tests (also shader/key_tests.rs).
#[cfg(test)]
#[path = "../../../crates/victory-shader/build/srchash.rs"]
pub(crate) mod srchash;

/// With one of these set, to whatever value, there are no marks. RADV keeps no build under ACO_DEBUG, some RADV_DEBUG
/// words, a shader dump or with a buffer for shader prints (`radv_device_is_cache_disabled`,
/// `radv_pipeline_skip_shaders_cache`, Mesa 26.3), nor Mesa under MESA_GLSL_DISABLE_IO_OPT; a trace puts shader text
/// into the builds; and our two debug patches write an address of this run into the shader.
const NONE_WITH: [&str; 7] = ["RADV_DEBUG", "RADV_PRINTF_BUFFER_SIZE", "ACO_DEBUG", "MESA_GLSL_DISABLE_IO_OPT", "MESA_VK_TRACE", "VKB_VALDUMP", "VKB_MSDEBUG"];

/// Nor with any variable that begins so: they choose another kind of cache, its parts, or read-only caches beside it.
/// Only Mesa's usual one, a file per entry, is known here.
const OTHER_CACHES: &str = "MESA_DISK_CACHE_";

/// Whether `name` is in the marks' name with its value: our depth format stand-in, and every other switch of the
/// driver and its compilers (which of them change a build is the driver's affair; one too many costs a build ahead).
/// Each of the driver's options is also a variable with the option's own name, `radv_...` or `vk_...` (util/xmlconfig.c
/// `driParseOptionInfo`, `radv_drirc_gen.py`). Left out are those that only say where the cache is and how big.
fn part_of_the_name(name: &str) -> bool {
    let prefix = |p: &str| name.get(..p.len()).is_some_and(|n| n.eq_ignore_ascii_case(p));
    let place = ["MESA_SHADER_CACHE_", "MESA_GLSL_CACHE_"].iter().any(|p| name.starts_with(p));
    name == "VKB_NO_D16S8" || name.starts_with("vk_") || !place && ["RADV_", "ACO_", "NIR_", "AMD_", "MESA_"].into_iter().any(prefix)
}

/// The file in Mesa's folder that holds the folder's name.
const TOKEN: &str = "vkback-marks";

type Env = BTreeMap<String, OsString>;

/// Every variable [`scope`] looks at, as this process has it.
fn environment() -> Env {
    let mut env: Env = std::env::vars_os().filter_map(|(n, v)| Some((n.into_string().ok()?, v))).filter(|(n, _)| part_of_the_name(n)).collect();
    for (name, value) in [
        ("MESA_SHADER_CACHE_DISABLE", std::env::var_os("MESA_SHADER_CACHE_DISABLE")),
        ("MESA_GLSL_CACHE_DISABLE", std::env::var_os("MESA_GLSL_CACHE_DISABLE")),
        ("MESA_SHADER_CACHE_DIR", std::env::var_os("MESA_SHADER_CACHE_DIR")),
        ("MESA_GLSL_CACHE_DIR", std::env::var_os("MESA_GLSL_CACHE_DIR")),
        ("XDG_CACHE_HOME", std::env::var_os("XDG_CACHE_HOME")),
        ("HOME", std::env::var_os("HOME")),
        ("DRIRC_CONFIGDIR", std::env::var_os("DRIRC_CONFIGDIR")),
        ("VKB_VALDUMP", std::env::var_os("VKB_VALDUMP")),
        ("VKB_MSDEBUG", std::env::var_os("VKB_MSDEBUG")),
    ] {
        if let Some(v) = value {
            env.insert(name.to_owned(), v);
        }
    }
    env
}

/// The name of this process's marks, or why it has none. Asked for after the device is made: by then Mesa has made its folder.
pub fn of_run(driver: &str) -> Result<String, String> {
    scope(driver, env!("VKBACK_RECIPE"), &environment())
}

/// A yes or no as Mesa reads it (`debug_parse_bool_option`): any other word is the default.
fn yes(env: &Env, name: &str, default: bool) -> bool {
    match env.get(name).map(|v| v.to_string_lossy().to_ascii_lowercase()).as_deref() {
        Some("1" | "y" | "yes" | "t" | "true") => true,
        Some("0" | "n" | "no" | "f" | "false") => false,
        _ => default,
    }
}

/// `HOME` and what follows it, put together as Mesa does it (an empty HOME is the root).
fn in_home(home: &OsString, rest: &str) -> OsString {
    let mut p = home.clone();
    p.push(rest);
    p
}

/// The files the driver's options come from, in the order Mesa reads them (util/xmlconfig.c `driParseConfigFiles`):
/// the `.conf` files of each folder DRIRC_CONFIGDIR names; without it those of the package and /etc/drirc; then
/// ~/.drirc. One that is not there changes nothing.
fn option_files(env: &Env) -> Vec<PathBuf> {
    let set: Option<Vec<PathBuf>> = env.get("DRIRC_CONFIGDIR").map(|v| std::env::split_paths(v).filter(|d| !d.as_os_str().is_empty()).collect());
    let mut files = Vec::new();
    for dir in set.clone().unwrap_or_else(|| vec![PathBuf::from("/usr/share/drirc.d")]) {
        let mut of_dir: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "conf")).collect();
        of_dir.sort();
        files.append(&mut of_dir);
    }
    if set.is_none() {
        files.push("/etc/drirc".into());
    }
    files.extend(env.get("HOME").map(|h| in_home(h, "/.drirc").into()));
    files
}

/// The folder of Mesa's disk cache, found as Mesa 26.3 finds it (util/disk_cache.c `disk_cache_create`,
/// util/disk_cache_os.c `disk_cache_generate_cache_dir`), or why this run has none.
fn mesa_folder(env: &Env) -> Result<PathBuf, String> {
    let off = if env.contains_key("MESA_SHADER_CACHE_DISABLE") { "MESA_SHADER_CACHE_DISABLE" } else { "MESA_GLSL_CACHE_DISABLE" };
    if yes(env, off, false) {
        return Err(format!("Mesa's disk cache is off ({off})"));
    }
    // The first that is set counts, also an empty one (which then names a folder in /, and Mesa has no cache).
    let mut base = ["MESA_SHADER_CACHE_DIR", "MESA_GLSL_CACHE_DIR", "XDG_CACHE_HOME"].iter().find_map(|n| env.get(*n)).cloned();
    if base.is_none() {
        base = env.get("HOME").map(|h| in_home(h, "/.cache"));
    }
    let mut folder = base.ok_or("no folder for Mesa's disk cache (HOME is not set)")?;
    folder.push("/mesa_shader_cache");
    // One name for one folder, however it is written.
    let folder = std::fs::canonicalize(&folder).map_err(|e| format!("Mesa has no cache folder {}: {e}", folder.display()))?;
    // Mesa has no cache in a folder it cannot write to, or without its index there (which it made by now).
    for path in [folder.clone(), folder.join("index")] {
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: a C string that lives over the call.
        if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
            return Err(format!("Mesa's cache folder, {}: {}", path.display(), std::io::Error::last_os_error()));
        }
    }
    Ok(folder)
}

/// The name of the marks of a run with `recipe` and `env`, or why it has none.
fn scope(driver: &str, recipe: &str, env: &Env) -> Result<String, String> {
    if let Some(n) = env.keys().find(|n| NONE_WITH.contains(&n.as_str()) || n.starts_with(OTHER_CACHES)) {
        return Err(format!("{n} is set"));
    }
    let folder = mesa_folder(env)?;
    let mut h = blake3::Hasher::new();
    let mut part = |b: &[u8]| {
        h.update(&(b.len() as u64).to_le_bytes());
        h.update(b);
    };
    part(folder.as_os_str().as_encoded_bytes());
    part(token(&folder)?.as_bytes());
    part(recipe.as_bytes());
    // With any value: an option set to 0 takes back what a file says.
    for (name, value) in env.iter().filter(|(n, _)| part_of_the_name(n)) {
        part(name.as_bytes());
        part(value.as_encoded_bytes());
    }
    // A file that cannot be read counts as not there: the driver does not read it either.
    for text in option_files(env).iter().filter_map(|f| std::fs::read(f).ok()) {
        part(&text);
    }
    Ok(format!("{driver}-{}", &h.finalize().to_hex()[..32]))
}

/// The folder's random name, from its file; made if the folder has none (or a broken one).
fn token(dir: &Path) -> Result<String, String> {
    let path = dir.join(TOKEN);
    let of = |e: std::io::Error| format!("{}: {e}", path.display());
    let read = || std::fs::read_to_string(&path).ok().filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()));
    if let Some(t) = read() {
        return Ok(t);
    }
    if path.exists() && read().is_none() {
        std::fs::remove_file(&path).map_err(of)?;
    }
    let mut random = [0u8; 16];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom").map_err(of)?, &mut random).map_err(of)?;
    let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
    // Whole or not there, and the first of several runs wins: a link never replaces a file.
    let tmp = dir.join(format!("{TOKEN}.{name}"));
    let linked = std::fs::write(&tmp, &name).and_then(|()| std::fs::hard_link(&tmp, &path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(of(e)),
        _ => read().ok_or_else(|| format!("{}: written, but not read back", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that holds Mesa's cache folder `kind`, as Mesa leaves it.
    fn scratch(name: &str, kind: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vkback-marks-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        mesa_makes(&d.join(kind));
        d
    }

    fn mesa_makes(folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("index"), b"mesa's own").unwrap();
    }

    fn env(of: &[(&str, &str)]) -> Env {
        of.iter().map(|(n, v)| ((*n).to_owned(), (*v).into())).collect()
    }

    /// The scope of a run whose cache folder is in `base`, with `more` variables set.
    fn at(base: &Path, more: &[(&str, &str)]) -> Result<String, String> {
        let mut e = env(more);
        e.insert("MESA_SHADER_CACHE_DIR".into(), base.into());
        scope("1002-7550-aa", "recipe", &e)
    }

    #[test]
    fn the_same_folder_keeps_its_marks() {
        let d = scratch("same", "mesa_shader_cache");
        let first = at(&d, &[]).unwrap();
        assert!(first.starts_with("1002-7550-aa-"));
        std::fs::write(d.join("mesa_shader_cache").join("index"), b"mesa's own, changed").unwrap();
        // A copy somebody keeps beside it, and another kind that some other program made.
        for other in ["mesa_shader_cache.bak", "mesa_shader_cache_db"] {
            std::fs::create_dir(d.join(other)).unwrap();
        }
        assert_eq!(at(&d, &[]).unwrap(), first);
        assert_eq!(at(&d.join("mesa_shader_cache/.."), &[]).unwrap(), first, "the same folder, written another way");
        let home = env(&[("HOME", d.join("no").to_str().unwrap()), ("XDG_CACHE_HOME", d.to_str().unwrap())]);
        assert_eq!(scope("1002-7550-aa", "recipe", &home).unwrap(), first, "found another way");
        assert_ne!(scope("1002-7550-bb", "recipe", &home).unwrap(), first, "another driver");
        assert_ne!(scope("1002-7550-aa", "recipe 2", &home).unwrap(), first, "another recipe");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The fault this is for: the marks said "built" after the folder was emptied.
    #[test]
    fn an_emptied_folder_loses_its_marks() {
        let d = scratch("emptied", "mesa_shader_cache");
        let mesa = d.join("mesa_shader_cache");
        let full = at(&d, &[]).unwrap();
        assert_eq!(std::fs::read_dir(&mesa).unwrap().count(), 2, "nothing but the index and the name is left there");
        std::fs::remove_dir_all(&mesa).unwrap();
        assert!(at(&d, &[]).is_err(), "a folder Mesa did not make is not made here");
        mesa_makes(&mesa);
        let emptied = at(&d, &[]).unwrap();
        assert_ne!(emptied, full);
        std::fs::write(mesa.join(TOKEN), b"").unwrap();
        assert_ne!(at(&d, &[]).unwrap(), emptied, "a broken name is made again");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two folders never share marks, a copy of one with its name in it neither (the copy may be of any age).
    #[test]
    fn another_or_a_copied_folder_has_marks_of_its_own() {
        let (a, b) = (scratch("a", "mesa_shader_cache"), scratch("b", "mesa_shader_cache"));
        let first = at(&a, &[]).unwrap();
        std::fs::copy(a.join("mesa_shader_cache").join(TOKEN), b.join("mesa_shader_cache").join(TOKEN)).unwrap();
        assert_ne!(at(&b, &[]).unwrap(), first);
        assert_eq!(at(&a, &[]).unwrap(), first);
        let _ = (std::fs::remove_dir_all(&a), std::fs::remove_dir_all(&b));
    }

    /// Runs that start together on a folder without a name get the same one.
    #[test]
    fn the_first_name_wins() {
        let d = scratch("race", "mesa_shader_cache");
        for _ in 0..50 {
            let _ = std::fs::remove_file(d.join(TOKEN));
            let start = std::sync::Barrier::new(8);
            let names: std::collections::BTreeSet<String> = std::thread::scope(|s| {
                let t: Vec<_> = (0..8).map(|_| s.spawn(|| (start.wait(), token(&d).unwrap()).1)).collect();
                t.into_iter().map(|t| t.join().unwrap()).collect()
            });
            assert_eq!(names.len(), 1);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_variable_that_changes_the_pipelines_changes_the_marks() {
        let d = scratch("variables", "mesa_shader_cache");
        let plain = at(&d, &[]).unwrap();
        let mut seen = vec![plain.clone()];
        for v in ["VKB_NO_D16S8", "RADV_PERFTEST", "RADV_EXPERIMENTAL", "RADV_FORCE_VRS", "AMD_DEBUG", "radv_split_fma", "vk_lower_terminate_to_discard", "MESA_PROCESS_NAME", "MESA_DRICONF_EXECUTABLE_OVERRIDE", "MESA_SPIRV_READ_PATH"] {
            seen.push(at(&d, &[(v, "1")]).unwrap());
        }
        for value in ["2", "0", ""] {
            seen.push(at(&d, &[("radv_split_fma", value)]).unwrap());
        }
        let n = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), n, "each variable counts, by its name and its value");
        assert_eq!(at(&d, &[("VKB_OTHER", "1"), ("VK_LAYER_PATH", "/x"), ("MESA_SHADER_CACHE_MAX_SIZE", "16G")]).unwrap(), plain, "not one that counts");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The driver's options can come from files, and then no variable says so.
    #[test]
    fn a_file_with_options_changes_the_marks() {
        let d = scratch("options", "mesa_shader_cache");
        let (home, a, b) = (d.join("home"), d.join("a"), d.join("b"));
        for f in [&home, &a, &b] {
            std::fs::create_dir(f).unwrap();
        }
        let dirs = format!("{}::{}", a.display(), b.display());
        let of = || at(&d, &[("HOME", home.to_str().unwrap()), ("DRIRC_CONFIGDIR", &dirs)]).unwrap();
        let mut seen = vec![of()];
        for file in [home.join(".drirc"), a.join("10-x.conf"), b.join("00-y.conf")] {
            for text in ["<driconf/>", "<driconf></driconf>"] {
                std::fs::write(&file, text).unwrap();
                seen.push(of());
            }
        }
        let n = seen.len();
        assert_eq!(seen.iter().collect::<std::collections::BTreeSet<_>>().len(), n, "each file counts, by what is in it");
        std::fs::write(a.join("README"), "not read by Mesa").unwrap();
        assert_eq!(of(), seen[n - 1]);
        // In Mesa's order, and without DRIRC_CONFIGDIR the places Mesa is built with.
        let files = option_files(&env(&[("HOME", ""), ("DRIRC_CONFIGDIR", &dirs)]));
        assert_eq!(files, [a.join("10-x.conf"), b.join("00-y.conf"), "/.drirc".into()]);
        let files = option_files(&env(&[("HOME", "/h")]));
        let (package, rest) = files.split_at(files.len() - 2);
        assert_eq!(rest, [Path::new("/etc/drirc"), Path::new("/h/.drirc")]);
        assert!(package.iter().all(|f| f.parent() == Some(Path::new("/usr/share/drirc.d"))), "{package:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The folder is the one Mesa uses, by its own rules; with none, no marks.
    #[test]
    fn the_folder_is_the_one_mesa_uses() {
        let d = scratch("rules", "mesa_shader_cache");
        for k in [".cache/mesa_shader_cache", "old/mesa_shader_cache"] {
            mesa_makes(&d.join(k));
        }
        let root = std::fs::canonicalize(&d).unwrap();
        let (base, old) = (d.to_str().unwrap(), d.join("old").to_str().unwrap().to_owned());
        let folder = |of: &[(&str, &str)]| mesa_folder(&env(of)).map(|f| f.strip_prefix(&root).unwrap().to_str().unwrap().to_owned());
        for (vars, want) in [
            (vec![("HOME", base)], ".cache/mesa_shader_cache"),
            (vec![("HOME", base), ("MESA_GLSL_CACHE_DIR", &*old)], "old/mesa_shader_cache"),
            (vec![("MESA_SHADER_CACHE_DIR", base), ("MESA_GLSL_CACHE_DIR", &*old), ("XDG_CACHE_HOME", "/none")], "mesa_shader_cache"),
            (vec![("XDG_CACHE_HOME", base), ("MESA_SHADER_CACHE_DISABLE", "0"), ("MESA_GLSL_CACHE_DISABLE", "1")], "mesa_shader_cache"),
        ] {
            assert_eq!(folder(&vars).as_deref(), Ok(want), "{vars:?}");
        }
        for vars in [
            vec![],
            vec![("HOME", base), ("XDG_CACHE_HOME", "")],
            vec![("HOME", base), ("MESA_SHADER_CACHE_DISABLE", "Yes")],
            vec![("HOME", base), ("MESA_GLSL_CACHE_DISABLE", "true")],
            vec![("HOME", "/none")],
        ] {
            assert!(folder(&vars).is_err(), "{vars:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_marks_where_nothing_keeps_the_builds() {
        let d = scratch("off", "mesa_shader_cache");
        let caches = ["MESA_DISK_CACHE_SINGLE_FILE", "MESA_DISK_CACHE_DATABASE", "MESA_DISK_CACHE_DATABASE_NUM_PARTS", "MESA_DISK_CACHE_READ_ONLY_FOZ_DBS"];
        for n in NONE_WITH.into_iter().chain(caches) {
            // "0" is also the beginning of a shader's hash (VKB_VALDUMP, VKB_MSDEBUG).
            for value in ["nocache", "0", ""] {
                assert_eq!(at(&d, &[(n, value)]).unwrap_err(), format!("{n} is set"));
            }
        }
        // A folder that was named once, and cannot be written any more (root can write to all).
        at(&d, &[]).unwrap();
        let mesa = d.join("mesa_shader_cache");
        let mode = |p: &Path, m| std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(m)).unwrap();
        for (path, closed, open) in [(mesa.clone(), 0o500, 0o700), (mesa.join("index"), 0o400, 0o600)] {
            mode(&path, closed);
            // SAFETY: asks for this process's user only.
            if unsafe { libc::geteuid() } != 0 {
                assert!(at(&d, &[]).is_err(), "{}", path.display());
            }
            mode(&path, open);
        }
        std::fs::remove_file(mesa.join("index")).unwrap();
        assert!(at(&d, &[]).is_err(), "Mesa never opened this folder");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Every variable the rules above name is also read (one left out would count as never set).
    #[test]
    fn every_variable_asked_for_is_read() {
        let text = include_str!("marks.rs");
        let (code, _) = text.split_once("mod tests {").unwrap();
        let asked: std::collections::BTreeSet<&str> = code.split('"').skip(1).step_by(2).filter(|s| s.contains('_') && !s.ends_with('_') && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')).collect();
        assert!(asked.contains("MESA_GLSL_CACHE_DIR") && asked.contains("VKB_VALDUMP"), "{asked:?}");
        for n in asked {
            assert!(n == "VKBACK_RECIPE" || part_of_the_name(n) || code.contains(&format!("(\"{n}\", std::env::var_os(\"{n}\"))")), "{n} is never read");
        }
    }

    /// The recipe: the same for other comments and tests, another for other code, and it says so when a part is gone.
    #[test]
    fn the_recipe_is_the_code() {
        let file = |f: &str| std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(f)).map_err(|e| format!("{f}: {e}"));
        let plain = recipe::of(file).unwrap();
        assert_eq!(plain, env!("VKBACK_RECIPE"), "as build.rs made it");
        for (name, parts) in recipe::RECIPE {
            let with = |more: &str, at: usize| recipe::of(|f| file(f).map(|mut t| (if f == name { t.insert_str(at, more) }, t).1)).unwrap();
            assert_eq!(with("// a comment\n", 0), plain, "{name}");
            if parts.is_empty() {
                assert_ne!(with("pub fn another() {}\n", file(name).unwrap().find("\nuse ").map_or(0, |i| i + 1)), plain, "{name}");
            }
        }
        let gone = recipe::of(|f| file(f).map(|t| t.replace("fn key_of<", "fn key_from<"))).unwrap_err();
        assert!(gone.contains("key_of") && gone.contains("0 times"), "{gone}");
        let changed = recipe::of(|f| file(f).map(|t| t.replace("pub const RAW_TWIN: u32 = 1 << 21;", "pub const RAW_TWIN: u32 = 1 << 20;"))).unwrap();
        assert_ne!(changed, plain, "a constant ends at its semicolon, its value inside");
    }
}
