//! Scripted input for unattended runs, diagnostics builds only (moved out of gameinput.rs
//! unchanged, 2026-12-08, so new scripted input has room under the file-size rule). Its tests
//! build for Windows only (victory-hle needs `windows_sys`) and run under Proton wine, not in
//! CI (docs/learnings/save.md, "Testing victory-hle"):
//! - `VICTORY_KEYS=<seconds>:<key>,...`: keys held at set times after input starts;
//! - `VICTORY_KEYS_FILE=<path>`: live keys, one a line appended to the file, and pad lines
//!   (`pad set <fields> [for <s>]`, `pad release`) that set a scripted pad, run in file order
//!   ([`Queue`]; docs/learnings/running-the-game.md lists the line forms).
//! Keys press as the host keyboard would; the stand-in pad's table maps them to buttons. The
//! scripted pad merges into the pad the title sees (`State::poll`). Neither depends on window
//! focus (real keys do).

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::PadState;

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
    down.extend(sent().0);
    down
}

/// The scripted pad of `VICTORY_KEYS_FILE`'s pad lines now (all zero without them).
pub(super) fn pad() -> PadState {
    sent().1
}

/// The gap after a key or a timed pad line before the next line runs.
const GAP: Duration = Duration::from_millis(200);

/// What `VICTORY_KEYS_FILE` holds down now: the key, if any, and the scripted pad.
fn sent() -> (Option<u8>, PadState) {
    struct Sent {
        /// Bytes of the file read so far.
        read: u64,
        last_poll: Option<Instant>,
        queue: Queue,
    }
    static PATH: LazyLock<Option<std::path::PathBuf>> =
        LazyLock::new(|| std::env::var_os("VICTORY_KEYS_FILE").map(Into::into));
    static SENT: Mutex<Sent> = Mutex::new(Sent {
        read: 0,
        last_poll: None,
        queue: Queue::new(),
    });
    let Some(path) = PATH.as_ref() else {
        return (None, PadState::default());
    };
    let mut sent = SENT.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if sent
        .last_poll
        .is_none_or(|t| now - t >= Duration::from_millis(100))
    {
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
                    match parse_line(line) {
                        Ok(Some(l)) => sent.queue.waiting.push_back(l),
                        Ok(None) => {}
                        Err(Bad::Key) => tracing::warn!(line, "VICTORY_KEYS_FILE: not a key"),
                        Err(Bad::Pad(why)) => {
                            tracing::warn!(line, why, "VICTORY_KEYS_FILE: bad pad line")
                        }
                    }
                }
            }
        }
    }
    sent.queue.step(now)
}

/// One line of the keys file.
#[derive(Clone, Debug, PartialEq)]
enum Line {
    /// `<key> [<seconds>]`: a key held that long (0.2 s by default).
    Key { vk: u8, hold: Duration },
    /// `pad set <fields> [for <s>]`: the named fields of the scripted pad at once; with `for`, the
    /// named fields go back to the values they had just before, after `<s>`.
    Pad { set: Fields, hold: Option<Duration> },
    /// `pad release`: the whole scripted pad back to zero.
    Release,
}

/// Why a line was not taken.
#[derive(Debug, PartialEq)]
enum Bad {
    Key,
    Pad(String),
}

/// The fields a pad line names (`None`: not named, left as it is).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Fields {
    buttons: Option<u32>,
    left_trigger: Option<f32>,
    right_trigger: Option<f32>,
    left_x: Option<f32>,
    left_y: Option<f32>,
    right_x: Option<f32>,
    right_y: Option<f32>,
}

impl Fields {
    /// Writes the named fields into `pad`; returns what they were before.
    fn apply(&self, pad: &mut PadState) -> Fields {
        let mut before = Fields::default();
        if let Some(v) = self.buttons {
            before.buttons = Some(std::mem::replace(&mut pad.buttons, v));
        }
        for (new, field, old) in [
            (
                self.left_trigger,
                &mut pad.left_trigger,
                &mut before.left_trigger,
            ),
            (
                self.right_trigger,
                &mut pad.right_trigger,
                &mut before.right_trigger,
            ),
            (self.left_x, &mut pad.left_x, &mut before.left_x),
            (self.left_y, &mut pad.left_y, &mut before.left_y),
            (self.right_x, &mut pad.right_x, &mut before.right_x),
            (self.right_y, &mut pad.right_y, &mut before.right_y),
        ] {
            if let Some(v) = new {
                *old = Some(std::mem::replace(field, v));
            }
        }
        before
    }
}

/// Pad button names of pad lines, as the stand-in pad's README table names them.
const PAD_BUTTONS: [(&str, u32); 14] = [
    ("A", super::A),
    ("B", super::B),
    ("X", super::X),
    ("Y", super::Y),
    ("Menu", super::MENU),
    ("View", super::VIEW),
    ("Up", super::UP),
    ("Down", super::DOWN),
    ("Left", super::LEFT),
    ("Right", super::RIGHT),
    ("LB", super::LEFT_SHOULDER),
    ("RB", super::RIGHT_SHOULDER),
    ("LS", super::LEFT_STICK),
    ("RS", super::RIGHT_STICK),
];

/// The shortest and longest `for` of a pad line.
const PAD_FOR: (f64, f64) = (0.05, 30.0);

/// Parses one keys-file line; `Ok(None)` for a blank line.
fn parse_line(line: &str) -> Result<Option<Line>, Bad> {
    let t = line.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if let Some(rest) = t.strip_prefix("pad ") {
        return parse_pad(rest.trim()).map(Some).map_err(Bad::Pad);
    }
    // Key lines exactly as before pad lines existed.
    let (key, hold) = match t.split_once(' ') {
        Some((key, secs)) => (
            key,
            secs.trim()
                .parse::<f64>()
                .ok()
                .and_then(|s| Duration::try_from_secs_f64(s).ok()),
        ),
        None => (line, Some(GAP)),
    };
    match (key_code(key), hold) {
        (Some(vk), Some(hold)) => Ok(Some(Line::Key { vk, hold })),
        _ => Err(Bad::Key),
    }
}

fn parse_pad(rest: &str) -> Result<Line, String> {
    let mut words = rest.split_whitespace();
    match words.next() {
        Some("release") => match words.next() {
            None => Ok(Line::Release),
            Some(w) => Err(format!("nothing may follow `pad release` (found {w:?})")),
        },
        Some("set") => {
            let mut set = Fields::default();
            let mut hold = None;
            let mut named = 0;
            while let Some(w) = words.next() {
                if w == "for" {
                    let secs = words.next().ok_or("`for` needs seconds")?;
                    let s: f64 = secs
                        .parse()
                        .map_err(|_| format!("`for {secs}`: not a number"))?;
                    if !(PAD_FOR.0..=PAD_FOR.1).contains(&s) {
                        return Err(format!(
                            "`for {secs}`: from {} to {} s",
                            PAD_FOR.0, PAD_FOR.1
                        ));
                    }
                    hold = Some(Duration::from_secs_f64(s));
                    if let Some(extra) = words.next() {
                        return Err(format!("nothing may follow `for <s>` (found {extra:?})"));
                    }
                    break;
                }
                let (name, value) = w
                    .split_once('=')
                    .ok_or_else(|| format!("{w:?}: expected <field>=<value>"))?;
                if name == "buttons" {
                    if set.buttons.is_some() {
                        return Err("buttons named twice".to_owned());
                    }
                    let mut bits = 0;
                    if value != "none" {
                        for b in value.split('+') {
                            let &(_, bit) = PAD_BUTTONS
                                .iter()
                                .find(|(n, _)| *n == b)
                                .ok_or_else(|| format!("{b:?}: not a pad button"))?;
                            bits |= bit;
                        }
                    }
                    set.buttons = Some(bits);
                    named += 1;
                    continue;
                }
                let (field, range) = match name {
                    "lt" => (&mut set.left_trigger, 0.0..=1.0),
                    "rt" => (&mut set.right_trigger, 0.0..=1.0),
                    "lx" => (&mut set.left_x, -1.0..=1.0),
                    "ly" => (&mut set.left_y, -1.0..=1.0),
                    "rx" => (&mut set.right_x, -1.0..=1.0),
                    "ry" => (&mut set.right_y, -1.0..=1.0),
                    _ => return Err(format!("{name:?}: not a pad field")),
                };
                if field.is_some() {
                    return Err(format!("{name} named twice"));
                }
                let v: f32 = value.parse().map_err(|_| format!("{w:?}: not a number"))?;
                if !v.is_finite() || !range.contains(&v) {
                    return Err(format!("{w:?}: from {} to {}", range.start(), range.end()));
                }
                *field = Some(v);
                named += 1;
            }
            if named == 0 {
                return Err("`pad set` names no field".to_owned());
            }
            Ok(Line::Pad { set, hold })
        }
        _ => Err("expected `pad set ...` or `pad release`".to_owned()),
    }
}

/// What runs now.
#[derive(Clone, Copy, Debug)]
enum Running {
    Key { vk: u8, until: Instant },
    Pad { until: Instant, restore: Fields },
}

/// The keys file's lines in file order: one key or timed pad line at a time, each followed by a
/// 0.2 s gap; an untimed pad line takes no time and no gap but still waits its turn.
struct Queue {
    waiting: VecDeque<Line>,
    running: Option<Running>,
    /// Nothing runs before this.
    next_at: Option<Instant>,
    /// The scripted pad.
    pad: PadState,
}

impl Queue {
    const fn new() -> Queue {
        Queue {
            waiting: VecDeque::new(),
            running: None,
            next_at: None,
            pad: PadState {
                buttons: 0,
                left_trigger: 0.0,
                right_trigger: 0.0,
                left_x: 0.0,
                left_y: 0.0,
                right_x: 0.0,
                right_y: 0.0,
            },
        }
    }

    /// The key held and the scripted pad at `now` (calls come with `now` never going back).
    fn step(&mut self, now: Instant) -> (Option<u8>, PadState) {
        match self.running {
            Some(Running::Key { vk, until }) if now < until => return (Some(vk), self.pad),
            Some(Running::Pad { until, .. }) if now < until => return (None, self.pad),
            Some(Running::Pad { restore, .. }) => {
                restore.apply(&mut self.pad);
                tracing::info!(pad = ?self.pad, "VICTORY_KEYS_FILE: pad fields restored");
                self.running = None;
                self.next_at = Some(now + GAP);
            }
            Some(Running::Key { .. }) => {
                self.running = None;
                self.next_at = Some(now + GAP);
            }
            None => {}
        }
        loop {
            if self.next_at.is_some_and(|t| now < t) {
                return (None, self.pad);
            }
            let Some(line) = self.waiting.pop_front() else {
                return (None, self.pad);
            };
            match line {
                Line::Key { vk, hold } => {
                    tracing::info!(
                        vk,
                        hold_s = hold.as_secs_f64(),
                        "VICTORY_KEYS_FILE: key pressed"
                    );
                    self.running = Some(Running::Key {
                        vk,
                        until: now + hold,
                    });
                    return (Some(vk), self.pad);
                }
                Line::Release => {
                    self.pad = PadState::default();
                    tracing::info!("VICTORY_KEYS_FILE: pad applied (release)");
                }
                Line::Pad { set, hold } => {
                    let restore = set.apply(&mut self.pad);
                    let hold_s = hold.map(|h| h.as_secs_f64());
                    tracing::info!(set = ?set, hold_s, "VICTORY_KEYS_FILE: pad applied");
                    if let Some(hold) = hold {
                        self.running = Some(Running::Pad {
                            until: now + hold,
                            restore,
                        });
                        return (None, self.pad);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn queue(lines: &[&str]) -> Queue {
        let mut q = Queue::new();
        for l in lines {
            q.waiting.push_back(parse_line(l).unwrap().unwrap());
        }
        q
    }

    #[test]
    fn key_lines_parse_as_before() {
        assert_eq!(
            parse_line("Enter"),
            Ok(Some(Line::Key {
                vk: 0x0D,
                hold: GAP
            }))
        );
        assert_eq!(
            parse_line("W 1.5"),
            Ok(Some(Line::Key {
                vk: b'W',
                hold: Duration::from_millis(1500)
            }))
        );
        assert_eq!(parse_line("  "), Ok(None));
        for bad in ["Jump", "W -1", "W x", "Enter 0.5 extra", "pad"] {
            assert_eq!(parse_line(bad), Err(Bad::Key), "{bad:?}");
        }
    }

    #[test]
    fn pad_lines_parse_and_bad_ones_are_refused() {
        assert_eq!(
            parse_line("pad set ly=1 rx=-0.5 buttons=A+RB for 2"),
            Ok(Some(Line::Pad {
                set: Fields {
                    buttons: Some(super::super::A | super::super::RIGHT_SHOULDER),
                    left_y: Some(1.0),
                    right_x: Some(-0.5),
                    ..Default::default()
                },
                hold: Some(Duration::from_secs(2)),
            }))
        );
        assert_eq!(
            parse_line("pad set buttons=none lt=0.25"),
            Ok(Some(Line::Pad {
                set: Fields {
                    buttons: Some(0),
                    left_trigger: Some(0.25),
                    ..Default::default()
                },
                hold: None
            }))
        );
        assert_eq!(parse_line("pad release"), Ok(Some(Line::Release)));
        for bad in [
            "pad set",
            "pad set for 1",
            "pad set jump=1",
            "pad set ly=1.5",
            "pad set lt=-0.1",
            "pad set rx=NaN",
            "pad set ry=inf",
            "pad set ly=1 ly=0",
            "pad set buttons=A buttons=B",
            "pad set buttons=A+Jump",
            "pad set ly=1 for 0.01",
            "pad set ly=1 for 31",
            "pad set ly=1 for",
            "pad set ly=1 for 1 rx=1",
            "pad set ly",
            "pad release now",
            "pad jump",
        ] {
            assert!(
                matches!(parse_line(bad), Err(Bad::Pad(_))),
                "{bad:?}: {:?}",
                parse_line(bad)
            );
        }
    }

    #[test]
    fn keys_keep_their_hold_and_gap() {
        let t = Instant::now();
        let mut q = queue(&["W 0.5", "Enter"]);
        assert_eq!(q.step(t).0, Some(b'W'));
        assert_eq!(q.step(ms(t, 499)).0, Some(b'W'));
        assert_eq!(q.step(ms(t, 500)).0, None, "let go after its hold");
        assert_eq!(q.step(ms(t, 699)).0, None, "the gap");
        assert_eq!(q.step(ms(t, 700)).0, Some(0x0D));
        assert_eq!(q.step(ms(t, 900)).0, None);
    }

    #[test]
    fn a_pad_line_is_one_step() {
        let t = Instant::now();
        let mut q = queue(&["pad set lx=-1 ly=0.5 buttons=A"]);
        let (key, pad) = q.step(t);
        assert_eq!(key, None);
        assert_eq!(
            (pad.left_x, pad.left_y, pad.buttons),
            (-1.0, 0.5, super::super::A)
        );
    }

    #[test]
    fn lines_run_in_file_order() {
        let t = Instant::now();
        let mut q = queue(&["W 0.3", "pad set ly=1", "Enter"]);
        let (key, pad) = q.step(t);
        assert_eq!(
            (key, pad.left_y),
            (Some(b'W'), 0.0),
            "the untimed pad line waits for the key"
        );
        // As for keys before P1: the gap starts at the poll that finds the key over (here 400 ms).
        assert_eq!(q.step(ms(t, 400)).1.left_y, 0.0, "and for the gap");
        assert_eq!(
            q.step(ms(t, 599)).1.left_y,
            0.0,
            "the gap runs from that poll"
        );
        // Its turn: applied, and the next key runs in the same poll (no time, no gap of its own).
        let (key, pad) = q.step(ms(t, 600));
        assert_eq!((key, pad.left_y), (Some(0x0D), 1.0));
        assert_eq!(q.step(ms(t, 2000)).1.left_y, 1.0, "an untimed line stays");
    }

    #[test]
    fn a_key_waits_behind_a_held_pad_line() {
        let t = Instant::now();
        let mut q = queue(&["pad set ly=1 for 1", "W 0.5"]);
        let up = PadState {
            left_y: 1.0,
            ..PadState::default()
        };
        assert_eq!(q.step(t), (None, up));
        assert_eq!(q.step(ms(t, 999)).0, None, "held: the key waits");
        let rest = (None, PadState::default());
        assert_eq!(q.step(ms(t, 1000)), rest, "restored, then the gap");
        assert_eq!(q.step(ms(t, 1199)).0, None);
        assert_eq!(q.step(ms(t, 1200)).0, Some(b'W'));
    }

    #[test]
    fn a_timed_pad_line_puts_back_what_was_there() {
        let t = Instant::now();
        let mut q = queue(&[
            "pad set ly=1 buttons=B",
            "pad set ly=-1 rx=0.5 for 1",
            "pad set rt=1 for 0.5",
            "pad release",
        ]);
        let (_, pad) = q.step(t);
        assert_eq!(
            (pad.left_y, pad.right_x, pad.buttons),
            (-1.0, 0.5, super::super::B)
        );
        assert_eq!(q.step(ms(t, 999)).1.left_y, -1.0);
        let pad = q.step(ms(t, 1000)).1;
        assert_eq!(
            (pad.left_y, pad.right_x, pad.buttons),
            (1.0, 0.0, super::super::B),
            "the values from just before"
        );
        assert_eq!(q.step(ms(t, 1199)).1.right_trigger, 0.0, "the gap");
        assert_eq!(q.step(ms(t, 1200)).1.right_trigger, 1.0);
        let pad = q.step(ms(t, 1700)).1;
        assert_eq!((pad.right_trigger, pad.left_y), (0.0, 1.0));
        assert_eq!(
            q.step(ms(t, 1900)).1,
            PadState::default(),
            "release after the gap"
        );
    }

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
