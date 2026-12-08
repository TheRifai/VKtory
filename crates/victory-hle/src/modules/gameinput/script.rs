//! Scripted input for unattended runs, diagnostics builds only (moved out of gameinput.rs
//! unchanged, 2026-12-08, so new scripted input has room under the file-size rule and its
//! tests run on every platform):
//! - `VICTORY_KEYS=<seconds>:<key>,...`: keys held at set times after input starts;
//! - `VICTORY_KEYS_FILE=<path>`: live keys, one a line appended to the file.
//! Both press keys as the host keyboard would; the stand-in pad's table maps them to buttons.
//! Neither depends on window focus (real keys do).

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A key name of the scripted keys: a letter, a digit, `F1`-`F12`, or `Enter`,
/// `Esc`, `Tab`, `Back`, `Up`, `Down`, `Left`, `Right`.
fn key_code(key: &str) -> Option<u8> {
    Some(match key.trim() {
        "Enter" => 0x0D,
        "Esc" => 0x1B,
        "Tab" => 0x09,
        "Back" => 0x08,
        "Up" => 0x26,
        "Down" => 0x28,
        "Left" => 0x25,
        "Right" => 0x27,
        // F1-F12 (vkback's hotkeys: `F9` = mark, see `hotkeys_down`).
        k if k.len() >= 2 && k.starts_with('F') && k[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => 0x6F + k[1..].parse::<u8>().unwrap(),
        k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => k.as_bytes()[0].to_ascii_uppercase(),
        _ => return None,
    })
}

/// Debugging aid: `VICTORY_KEYS=<seconds>:<key>,...` holds each key for
/// 0.2 s that long after input starts (`<from>-<to>:<key>`: all that
/// time), with or without focus (key names as [`key_code`]; the stand-in
/// pad's table maps them to buttons). Owner: gameinput test/diagnostic
/// harness; removal: not planned (test hook).
pub(crate) static KEYS: crate::env::Switch<Vec<(Duration, Duration, u8)>> =
    crate::env::Switch::new("VICTORY_KEYS", Vec::new, parse_keys);

pub(super) fn parse_keys(list: &str) -> Result<Vec<(Duration, Duration, u8)>, String> {
    if list.is_empty() {
        return Err("expected comma-separated <seconds>:<key> entries".to_owned());
    }
    let parse_time = |entry: &str, t: &str| -> Result<Duration, String> {
        let secs: f64 = t
            .trim()
            .parse()
            .map_err(|_| format!("entry {entry:?}: invalid time {:?}", t.trim()))?;
        Duration::try_from_secs_f64(secs)
            .map_err(|_| format!("entry {entry:?}: invalid time {:?}", t.trim()))
    };
    list.split(',')
        .map(|raw| {
            let entry = raw.trim();
            if entry.is_empty() {
                return Err("empty key entry".to_owned());
            }
            let (at, key) = entry
                .split_once(':')
                .ok_or_else(|| format!("entry {entry:?}: expected <time>:<key>"))?;
            let vk = key_code(key)
                .ok_or_else(|| format!("entry {entry:?}: unknown key {:?}", key.trim()))?;
            let (from, to) = match at.split_once('-') {
                Some((from, to)) => {
                    let from = parse_time(entry, from)?;
                    let to = parse_time(entry, to)?;
                    if to < from {
                        return Err(format!("entry {entry:?}: end time precedes start time"));
                    }
                    (from, to)
                }
                None => {
                    let from = parse_time(entry, at)?;
                    (from, from + Duration::from_millis(200))
                }
            };
            Ok((from, to, vk))
        })
        .collect()
}

/// Reads scripted keys (`VICTORY_KEYS`) and live keys (`VICTORY_KEYS_FILE`:
/// one key name a line appended to the file, each held 0.2 s after the one
/// before has been let go for 0.2 s, or `<key> <seconds>`).
pub(super) fn scripted() -> Vec<u8> {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    let now = start.elapsed();
    let mut down: Vec<u8> = KEYS
        .get()
        .iter()
        .filter(|&&(from, to, _)| (from..to).contains(&now))
        .map(|&(_, _, vk)| vk)
        .collect();
    down.extend(sent_keys());
    down
}

/// The key `VICTORY_KEYS_FILE` holds down now, if any.
fn sent_keys() -> Option<u8> {
    struct Sent {
        /// Bytes of the file read so far.
        read: u64,
        last_poll: Option<Instant>,
        /// Keys to press and how long each is held.
        waiting: VecDeque<(u8, Duration)>,
        /// The key held, since when and for how long.
        held: Option<(u8, Instant, Duration)>,
        /// No key before this.
        next_at: Option<Instant>,
    }
    static PATH: LazyLock<Option<std::path::PathBuf>> =
        LazyLock::new(|| std::env::var_os("VICTORY_KEYS_FILE").map(Into::into));
    static SENT: Mutex<Sent> =
        Mutex::new(Sent { read: 0, last_poll: None, waiting: VecDeque::new(), held: None, next_at: None });
    let path = PATH.as_ref()?;
    let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if sent.last_poll.is_none_or(|t| now - t >= Duration::from_millis(100)) {
        sent.last_poll = Some(now);
        if let Ok(bytes) = std::fs::read(path) {
            // Whole lines only; a shorter file starts over.
            if (bytes.len() as u64) < sent.read {
                sent.read = 0;
            }
            let fresh = &bytes[sent.read as usize..];
            if let Some(end) = fresh.iter().rposition(|&b| b == b'\n') {
                let text = String::from_utf8_lossy(&fresh[..end]).into_owned();
                sent.read += end as u64 + 1;
                for line in text.lines() {
                    let (key, hold) = match line.trim().split_once(' ') {
                        Some((key, secs)) => (key, secs.trim().parse::<f64>().ok().and_then(|s| Duration::try_from_secs_f64(s).ok())),
                        None => (line, Some(Duration::from_millis(200))),
                    };
                    match (key_code(key), hold) {
                        (Some(vk), Some(hold)) => sent.waiting.push_back((vk, hold)),
                        _ if line.trim().is_empty() => {}
                        _ => tracing::warn!(line, "VICTORY_KEYS_FILE: not a key"),
                    }
                }
            }
        }
    }
    if let Some((vk, since, hold)) = sent.held {
        if now - since < hold {
            return Some(vk);
        }
        sent.held = None;
        sent.next_at = Some(now + Duration::from_millis(200));
    }
    if sent.next_at.is_some_and(|t| now < t) {
        return None;
    }
    let (vk, hold) = sent.waiting.pop_front()?;
    tracing::info!(vk, hold_s = hold.as_secs_f64(), "VICTORY_KEYS_FILE: key pressed");
    sent.held = Some((vk, now, hold));
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn victory_keys_parses_schedule_and_rejects_malformed() {
        let parsed = parse_keys("30:Enter, 35-37.5:X").unwrap();
        assert_eq!(
            parsed,
            vec![
                (Duration::from_secs(30), Duration::from_millis(30_200), 0x0D),
                (Duration::from_secs(35), Duration::from_millis(37_500), b'X'),
            ]
        );
        assert_eq!(
            KEYS.parse_raw(Err(std::env::VarError::NotPresent)),
            Ok(Vec::new())
        );
        for bad in [
            "",
            "abc:Enter",
            "5:BadKey",
            "10-5:Enter",
            "-1:Enter",
            "5:Enter,",
            "no_colon",
        ] {
            let err = KEYS.parse_raw(Ok(bad.into())).unwrap_err();
            assert!(err.contains("VICTORY_KEYS"), "bad {bad:?}: {err}");
        }
    }
}
