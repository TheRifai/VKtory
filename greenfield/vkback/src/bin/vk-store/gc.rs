//! `vk-store gc`: the translator keys' databases not used for some days and not kept (see the
//! module text of vk-store.rs). The choice is `select`, a pure function of the listed files, the
//! time and the keys to keep; `run` lists the store, prints the choice and removes only with
//! `--delete`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Days without use before a key is listed, unless `--days` says otherwise.
const DAYS: u64 = 14;
const DAY: u64 = 24 * 60 * 60;

#[derive(Debug, Default, PartialEq)]
pub struct Opts {
    pub days: u64,
    pub keep: BTreeSet<String>,
    pub delete: bool,
}

/// `[--days N] [--keep tr-<key>]... [--delete]`. A value that does not parse stops the command.
pub fn args(a: &[String]) -> Result<Opts, String> {
    let mut o = Opts { days: DAYS, ..Opts::default() };
    let mut it = a.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--days" => o.days = it.next().and_then(|v| v.parse().ok()).ok_or("gc: --days wants a whole number of days")?,
            "--keep" => {
                let k = it.next().ok_or("gc: --keep wants a key (tr-<16 hex>)")?;
                if !is_key(k) {
                    return Err(format!("gc: --keep {k}: not a translator key (tr-<16 hex>)"));
                }
                o.keep.insert(k.clone());
            }
            "--delete" => o.delete = true,
            _ => return Err(format!("gc: unknown argument {x} (want --days N, --keep tr-<key>, --delete)")),
        }
    }
    Ok(o)
}

fn is_key(k: &str) -> bool {
    k.strip_prefix("tr-").is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The key a file of the databases folder belongs to: `tr-<key>.sqlite` and its `-wal`, `-shm`
/// and `-journal` files. Anything else (`source.sqlite`, `tmp/`) is no key's and never removed.
pub fn key_of(name: &str) -> Option<&str> {
    let (key, rest) = name.split_once(".sqlite")?;
    (is_key(key) && ["", "-wal", "-shm", "-journal"].contains(&rest)).then_some(key)
}

/// One key's database with the files beside it.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyDb {
    pub key: String,
    pub files: Vec<PathBuf>,
    pub bytes: u64,
    /// The database's modification time (its `-wal`/`-shm` files' only when it has none: any
    /// open makes those, `vk-store stat` too, so they would count every key as used).
    pub used: SystemTime,
}

/// Why a key stays, or how long it has not been used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Kept,
    Recent,
    Idle { days: u64 },
}

/// The choice: each key's verdict, in the order given. A key in `keep` stays however old; a key
/// used less than `days` days before `now` stays (a time after `now` counts as now); the rest are
/// idle.
pub fn select(dbs: &[KeyDb], now: SystemTime, days: u64, keep: &BTreeSet<String>) -> Vec<Verdict> {
    dbs.iter()
        .map(|d| {
            let idle = now.duration_since(d.used).unwrap_or(Duration::ZERO);
            if keep.contains(&d.key) {
                Verdict::Kept
            } else if idle < Duration::from_secs(days.saturating_mul(DAY)) {
                Verdict::Recent
            } else {
                Verdict::Idle { days: idle.as_secs() / DAY }
            }
        })
        .collect()
}

/// The keys' databases in folder `base`, by key.
pub fn list(base: &Path) -> Result<Vec<KeyDb>, String> {
    let mut by: BTreeMap<String, (KeyDb, bool)> = BTreeMap::new();
    for e in std::fs::read_dir(base).map_err(|e| format!("{}: {e}", base.display()))?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(key) = key_of(&name) else { continue };
        let m = e.metadata().map_err(|err| format!("{}: {err}", e.path().display()))?;
        if !m.is_file() {
            continue;
        }
        let used = m.modified().map_err(|err| format!("{}: {err}", e.path().display()))?;
        let main = name.ends_with(".sqlite");
        let (d, has_main) = by.entry(key.to_owned()).or_insert_with(|| (KeyDb { key: key.to_owned(), files: vec![], bytes: 0, used: SystemTime::UNIX_EPOCH }, false));
        d.files.push(e.path());
        d.bytes += m.len();
        if main {
            d.used = used;
            *has_main = true;
        } else if !*has_main {
            d.used = d.used.max(used);
        }
    }
    Ok(by.into_values().map(|(d, _)| d).collect())
}

fn gb(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

pub fn run(store: &Path, o: &Opts) -> Result<(), String> {
    let base = super::db_base(store);
    let dbs = list(&base)?;
    let mut keep = o.keep.clone();
    let current = match super::run_key() {
        Ok(k) => {
            keep.insert(k.folder.clone());
            format!("current key {} (this environment's, as warm computes it)", k.folder)
        }
        Err(e) => format!("no current key ({e})"),
    };
    // Removing without a key to keep could remove the one the next run reads.
    if o.delete && keep.is_empty() {
        return Err(format!("gc --delete: {current}: set VKB_DXIL_PROBE (and VKB_TRANSLATE_DIR) as for warm, or name the keys to keep with --keep"));
    }
    let verdicts = select(&dbs, SystemTime::now(), o.days, &keep);
    println!("vk-store gc: {}: {} translator keys, {:.1} GB; {current}", base.display(), dbs.len(), gb(dbs.iter().map(|d| d.bytes).sum()));
    let (mut n, mut bytes, mut removed, mut failed) = (0usize, 0u64, 0u64, 0usize);
    for (d, v) in dbs.iter().zip(&verdicts) {
        let what = match v {
            Verdict::Kept => "keep    (current or --keep)".to_owned(),
            Verdict::Recent => format!("keep    (used within {} days)", o.days),
            Verdict::Idle { days } => format!("remove  (not used for {days} days)"),
        };
        println!("  {what} {} {:.2} GB in {} files", d.key, gb(d.bytes), d.files.len());
        if !matches!(v, Verdict::Idle { .. }) {
            continue;
        }
        n += 1;
        bytes += d.bytes;
        if o.delete {
            for f in &d.files {
                match std::fs::metadata(f).map(|m| m.len()).and_then(|len| std::fs::remove_file(f).map(|()| len)) {
                    Ok(len) => removed += len,
                    Err(e) => {
                        failed += 1;
                        eprintln!("vk-store gc: {}: {e}", f.display());
                    }
                }
            }
        }
    }
    let what = format!("{n} keys not used for {} days and not kept, {:.1} GB", o.days, gb(bytes));
    if o.delete {
        println!("vk-store gc: {what}: {:.1} GB removed, {failed} files could not be removed", gb(removed));
    } else {
        println!("vk-store gc: {what}; dry run, nothing removed (--delete removes them)");
    }
    if failed > 0 { Err(format!("gc: {failed} files could not be removed")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn db(key: &str, days_ago: u64) -> KeyDb {
        KeyDb { key: key.into(), files: vec![], bytes: 1 << 30, used: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW - days_ago * DAY) }
    }

    fn at() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW)
    }

    const A: &str = "tr-0123456789abcdef";
    const B: &str = "tr-fedcba9876543210";
    const C: &str = "tr-00000000000000ff";

    #[test]
    fn idle_keys_go_and_kept_or_recent_ones_stay() {
        let dbs = [db(A, 30), db(B, 3), db(C, 30)];
        let keep = BTreeSet::from([C.to_owned()]);
        assert_eq!(select(&dbs, at(), 14, &keep), [Verdict::Idle { days: 30 }, Verdict::Recent, Verdict::Kept]);
    }

    #[test]
    fn the_limit_is_whole_days_and_its_edge_is_idle() {
        let just = KeyDb { used: at() - Duration::from_secs(14 * DAY - 1), ..db(A, 0) };
        assert_eq!(select(&[just], at(), 14, &BTreeSet::new()), [Verdict::Recent]);
        assert_eq!(select(&[db(A, 14)], at(), 14, &BTreeSet::new()), [Verdict::Idle { days: 14 }]);
        // --days 0: every key not kept is idle.
        assert_eq!(select(&[db(A, 0)], at(), 0, &BTreeSet::new()), [Verdict::Idle { days: 0 }]);
    }

    #[test]
    fn a_time_after_now_counts_as_now() {
        let ahead = KeyDb { used: at() + Duration::from_secs(5 * DAY), ..db(A, 0) };
        assert_eq!(select(&[ahead], at(), 14, &BTreeSet::new()), [Verdict::Recent]);
    }

    #[test]
    fn only_translator_databases_are_keys() {
        for (name, key) in [
            ("tr-0123456789abcdef.sqlite", Some(A)),
            ("tr-0123456789abcdef.sqlite-wal", Some(A)),
            ("tr-0123456789abcdef.sqlite-shm", Some(A)),
            ("tr-0123456789abcdef.sqlite-journal", Some(A)),
            ("source.sqlite", None),
            ("tmp", None),
            ("tr-0123456789abcde.sqlite", None),
            ("tr-0123456789abcdeg.sqlite", None),
            ("tr-0123456789abcdef.sqlite.bak", None),
            ("tr-0123456789abcdef.sqlite-wal2", None),
            ("tr-0123456789abcdef", None),
        ] {
            assert_eq!(key_of(name), key, "{name}");
        }
    }

    #[test]
    fn a_keys_files_are_listed_together_with_the_databases_time() {
        let d = std::env::temp_dir().join(format!("vk-store-gc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("tmp")).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(NOW);
        let new = old + Duration::from_secs(3 * DAY);
        // A's -shm is newer (an open that wrote nothing): A counts from its database. C has only a
        // -wal left: its time.
        for (name, len, t) in [(format!("{A}.sqlite-shm"), 10, new), (format!("{A}.sqlite"), 100, old), (format!("{B}.sqlite"), 7, old), (format!("{C}.sqlite-wal"), 3, new), ("source.sqlite".into(), 5, old)] {
            std::fs::write(d.join(&name), vec![0u8; len]).unwrap();
            std::fs::File::options().write(true).open(d.join(&name)).unwrap().set_modified(t).unwrap();
        }
        let got = list(&d).unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(got.iter().map(|k| (k.key.as_str(), k.files.len(), k.bytes, k.used)).collect::<Vec<_>>(), [(C, 1, 3, new), (A, 2, 110, old), (B, 1, 7, old)]);
    }

    #[test]
    fn arguments_parse_or_stop() {
        let s = |a: &[&str]| args(&a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(s(&[]).unwrap(), Opts { days: DAYS, keep: BTreeSet::new(), delete: false });
        let o = s(&["--days", "3", "--keep", A, "--keep", B]).unwrap();
        assert_eq!((o.days, o.keep.len(), o.delete), (3, 2, false));
        assert!(s(&["--delete"]).unwrap().delete);
        assert!(s(&["--days"]).is_err());
        assert!(s(&["--days", "x"]).is_err());
        assert!(s(&["--keep", "tr-1"]).is_err());
        assert!(s(&["--now"]).is_err());
    }
}
