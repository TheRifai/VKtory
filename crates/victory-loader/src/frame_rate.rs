//! `VICTORY_FRAME_RATE`: lifts the title's 30 fps limit. And `VICTORY_CLOCK_LOG`: how fast the title's
//! clocks run against real time, which is the check of it.
//!
//! The title's game clock moves by the measured time of each frame, but never by less than its shortest
//! step, 1/(frame-rate setting) s. So our frame clock alone must not go faster: at 40 fps every 25 ms frame
//! would move the game 33.3 ms. The change is therefore one of both:
//!
//! - the title's shortest step becomes 1 ms, so every frame moves the game by the time it took;
//! - for a named rate, the title's frame time follows it (its own handling of 40 and 60 fps);
//! - our frame clock (victory-gpu `frame.rs`) keeps the rate's interval, as the title would ask for a
//!   whole part of the display's rate (16.7 ms at 40 fps on 60 Hz).
//!
//! All of it or nothing: every byte of the three stretches of code is compared first, and a write that fails
//! puts the earlier ones back. The stored setting is never written.
//!
//! `uncapped` leaves the title's rate at 30: it sizes the title's clean-up per frame, which stays as it is
//! then. Only 40 and `uncapped` are meant to be gated; see docs/learnings/present.md, "Lifting the title's
//! 30 fps limit".
//!
//! The places in the title and the code written there: PengVIn `pengvin-loader` `frame_rate.rs` (4789c53),
//! GPL-3.0. All or nothing, putting back, and the clock line are ours.

use std::env::VarError;
use std::time::{Duration, Instant};

use victory_core::env::{Switch, SwitchCheck, validate_switches as validate};
use victory_sites::{FrameRate, Patch, Window};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The title's own rate: nothing is changed.
    Title,
    /// This many frames a second.
    Rate(u32),
    /// As many as the PC makes, up to [`TOP_RATE`].
    Uncapped,
    /// 25 ms frames without the title's change: the game must run too fast, or the clock line does not
    /// show what it is there to show.
    #[cfg(feature = "diagnostics")]
    ClockOnly,
}

/// Owner: the maintainer's yes of 2026-12-15 for this one change of the title. Reason: frame times under
/// 33.3 ms cannot show, and rates over 30 fps cannot be played, with the title's limit. Removal: none, a
/// user's choice.
static FRAME_RATE: Switch<Mode> = Switch::new("VICTORY_FRAME_RATE", || Mode::Title, parse);

/// Owner: the maintainer. Reason: shows whether the game runs at the right speed with `VICTORY_FRAME_RATE`.
/// Removal: when its rates are gated and no new one is asked for.
static CLOCK_LOG: Switch<bool> = Switch::new(
    "VICTORY_CLOCK_LOG",
    || false,
    |s| match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err("expected 0 or 1".to_owned()),
    },
);

/// The highest rate. `uncapped` keeps it too: the title's start screens would run at about 1000 a second.
const TOP_RATE: u32 = 240;

fn parse(value: &str) -> Result<Mode, String> {
    match value {
        "off" => Ok(Mode::Title),
        "uncapped" => Ok(Mode::Uncapped),
        #[cfg(feature = "diagnostics")]
        "clock-only" => Ok(Mode::ClockOnly),
        // Plain digits only, as in tools/proton-run.sh: `parse` alone takes "040" and "+40" too.
        _ => Some(value)
            .filter(|v| v.starts_with(|c| matches!(c, '1'..='9')))
            .and_then(|v| v.parse().ok())
            .filter(|rate| (31..=TOP_RATE).contains(rate))
            .map(Mode::Rate)
            .ok_or_else(|| "expected off, uncapped or 31..=240 (frames a second)".to_owned()),
    }
}

/// Validates this crate's switches before the title is read.
pub fn validate_switches(
    lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>,
) -> Result<(), String> {
    let switches: [&dyn SwitchCheck; 2] = [&FRAME_RATE, &CLOCK_LOG];
    validate(&switches, lookup)
}

/// `mov eax, 1000; jmp +13`: over the rest of the test and read, to the conversion of rax to a float. The
/// shortest step is one over this rate: 1 ms.
const STEP_CODE: [u8; 7] = [0xb8, 0xe8, 0x03, 0x00, 0x00, 0xeb, 0x0d];

/// `mov eax, rate; nop`, over the read of the setting.
fn rate_code(rate: u32) -> [u8; 6] {
    let [a, b, c, d] = rate.to_le_bytes();
    [0xb8, a, b, c, d, 0x90]
}

impl Mode {
    /// What our frame clock keeps, in microseconds.
    fn interval(self) -> Option<u32> {
        match self {
            Mode::Title => None,
            Mode::Rate(rate) => Some((1_000_000 + rate / 2) / rate),
            Mode::Uncapped => Mode::Rate(TOP_RATE).interval(),
            #[cfg(feature = "diagnostics")]
            Mode::ClockOnly => Some(25_000),
        }
    }

    /// The places to change and their new code.
    fn changes(self, f: &FrameRate) -> Vec<(&Window, Vec<u8>)> {
        let step = || (&f.step, STEP_CODE.to_vec());
        match self {
            Mode::Title => Vec::new(),
            Mode::Rate(rate) => {
                f.reads.iter().map(|w| (w, rate_code(rate).to_vec())).chain([step()]).collect()
            }
            Mode::Uncapped => vec![step()],
            #[cfg(feature = "diagnostics")]
            Mode::ClockOnly => Vec::new(),
        }
    }
}

/// Applies `VICTORY_FRAME_RATE` to the title mapped at `base` (`size` bytes): the interval our frame clock
/// has to keep, if the title was changed.
///
/// # Safety
/// `base` is the title's executable with that hash, mapped and bound to stay, and none of its code runs.
pub(crate) unsafe fn start(base: usize, size: usize, hash: &blake3::Hash) -> Option<u32> {
    let mode = *FRAME_RATE.get();
    if mode == Mode::Title {
        return None;
    }
    let sites = victory_sites::build(&hash.to_hex()).and_then(|b| b.frame_rate.as_ref());
    let done = match sites {
        // SAFETY: forwarded from this function's contract; `apply` compares the bytes again.
        Some(f) => unsafe { lift(base, size, f, mode, |p| crate::hooks::apply(base, p)) },
        None => Err("its places are not known for this title build".into()),
    };
    match done {
        #[cfg(feature = "diagnostics")]
        Ok(interval_us) if mode == Mode::ClockOnly => {
            tracing::warn!(
                interval_us,
                "VICTORY_FRAME_RATE=clock-only: a counter-check, the game runs too fast; never play or save with it"
            );
            Some(interval_us)
        }
        Ok(interval_us) => {
            tracing::info!(?mode, interval_us, "VICTORY_FRAME_RATE is on");
            Some(interval_us)
        }
        Err(why) => {
            tracing::warn!(?mode, "VICTORY_FRAME_RATE is left out, the title keeps its rate: {why}");
            None
        }
    }
}

/// Makes `mode`'s changes with `write`, all or none: the interval our clock has to keep, or why nothing was
/// changed. `write` changes a whole place or leaves it alone, and says which.
///
/// # Safety
/// `size` bytes are mapped and readable at `base`, and nothing writes them meanwhile.
unsafe fn lift(
    base: usize,
    size: usize,
    f: &FrameRate,
    mode: Mode,
    mut write: impl FnMut(&Patch) -> bool,
) -> Result<u32, String> {
    let interval = mode.interval().ok_or("no rate is asked for")?;
    for w in f.windows() {
        if w.rva.checked_add(w.bytes.len()).is_none_or(|end| end > size) {
            return Err(format!("{}: outside the image", w.what));
        }
        // SAFETY: inside the mapped image, checked above.
        let now = unsafe { std::slice::from_raw_parts((base + w.rva) as *const u8, w.bytes.len()) };
        if now != w.bytes {
            return Err(format!("{}: the bytes are not the expected ones", w.what));
        }
    }
    let changes = mode.changes(f);
    for (i, (w, new)) in changes.iter().enumerate() {
        if write(&Patch { what: w.what, rva: w.rva, expect: &w.bytes[..new.len()], new }) {
            continue;
        }
        for (w, new) in &changes[..i] {
            let back = Patch { what: "frame rate: put back", rva: w.rva, expect: new, new: &w.bytes[..new.len()] };
            assert!(write(&back), "VICTORY_FRAME_RATE: {} stays changed without the rest: stopping", w.what);
        }
        return Err(format!("{}: the write failed", w.what));
    }
    Ok(interval)
}

/// The title's clocks at one moment. The times only mean something against each other.
#[derive(Debug, PartialEq)]
struct Clocks {
    /// The game's timer, in milliseconds, and its number of steps.
    game: [u32; 2],
    /// The same with the measured time of each frame, unlimited.
    unlimited: [u32; 2],
    world: [u32; 8],
    shortest_step: f32,
}

impl Clocks {
    /// # Safety
    /// The places of `f` are mapped and readable at `base`.
    unsafe fn read(base: usize, f: &FrameRate) -> Self {
        // SAFETY: from the contract. The title may write meanwhile: a plain load of each aligned word (a
        // timer's two are one), never reused.
        unsafe {
            let pair = |rva: usize| {
                let v = ((base + rva) as *const u64).read_volatile();
                [v as u32, (v >> 32) as u32]
            };
            Self {
                game: pair(f.game_timer),
                unlimited: pair(f.unlimited_timer),
                world: std::array::from_fn(|i| ((base + f.world_clock + 4 * i) as *const u32).read_volatile()),
                shortest_step: ((base + f.shortest_step) as *const f32).read_volatile(),
            }
        }
    }
}

/// With `VICTORY_CLOCK_LOG=1`, logs every 10 s the time since the start beside the clocks of the title mapped
/// at `base` and the frames begun (`frames`). Reads only, on a thread of its own.
pub fn log_clocks(base: usize, hash_hex: &str, frames: fn() -> u64) {
    if !*CLOCK_LOG.get() {
        return;
    }
    let Some(f) = victory_sites::build(hash_hex).and_then(|b| b.frame_rate.as_ref()) else {
        tracing::warn!("VICTORY_CLOCK_LOG: the clocks are not known for this title build");
        return;
    };
    let line = move || {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(10));
            let wall_ms = start.elapsed().as_millis() as u64;
            // SAFETY: this build's variables; the title's executable stays mapped to the end.
            let c = unsafe { Clocks::read(base, f) };
            tracing::info!(
                wall_ms,
                game_ms = c.game[0],
                game_steps = c.game[1],
                unlimited_ms = c.unlimited[0],
                frames = frames(),
                shortest_step_ms = c.shortest_step * 1000.0,
                world = ?c.world,
                "title clocks"
            );
        }
    };
    std::thread::Builder::new()
        .name("clock log".into())
        .spawn(line)
        .expect("VICTORY_CLOCK_LOG: no thread for the clock line");
}

#[cfg(test)]
#[path = "frame_rate_tests.rs"]
mod tests;
