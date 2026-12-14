//! `VICTORY_WEATHER_FIX`: the weather schedule that gets stuck after a scripted weather.
//!
//! The title looks its weather up in a calendar, with the world clock moved by a day offset and a
//! time offset ("the calendar's now"). A mission or a script can force a weather for a while; after
//! that the calendar takes over again. Four mistakes get in the way of that:
//!
//! 1. The release works the end of the last hold out from the plain clock, and the check that ends
//!    the hold uses the calendar's now. With a day offset above 0 the hold ends at once, below 0 the
//!    weather stays for days.
//! 2. Three looks into the calendar (two in the release, one for "in h hours") leave the time offset
//!    out, which the normal update puts in.
//! 3. "The day before" takes 1 from day 0 without a sign: some other day of the calendar.
//! 4. Clearing a lasting weather does nothing when none is forced, and then also leaves the lasting
//!    flag of a running change set, so that change never ends.
//!
//! **The fix** makes each of these places use the calendar's now, the last day before day 0, and
//! clears the flag. It writes no offset, and of the title's dates only the hold's end. What a save holds in weather can
//! still differ: the title saves the weather and the offsets it then has itself.
//!
//! Not covered: a script that sets a weather it says should not last, and a weather the calendar does
//! not have (ReVIctory's `weather_fix.rs` treats both). That fix makes the hold's end right the other
//! way round, so the two must never be put together.
//!
//! Adapted from VIctory-xmem `weather.rs`, `VICTORY_WEATHER=fix` (Tim-van-Oudheusden, def1129, after
//! PengVIn #1209), GPL-3.0-or-later.

use super::{Title, put_in, redirect, report::Counts, word};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use victory_sites::WeatherFix;

/// Owner: the maintainer's yes of 2026-12-14 for this one fix in the title's code. Reason: the
/// weather stays stuck after scripted weather. Removal: when game tests show the calendar keeps going
/// without it.
fn wanted() -> &'static str {
    word("VICTORY_WEATHER_FIX", std::env::var("VICTORY_WEATHER_FIX").ok().as_deref(), &["0", "1"])
}

/// The title's date and time: weekday, day, month, year, hours, minutes, seconds, milliseconds.
type Date = [u32; 8];

static TITLE: Title<WeatherFix> = Title::unset();

/// How often each place did something else than the title's own code there.
struct Changed {
    looks: AtomicU64,
    holds: AtomicU64,
    measured: AtomicU64,
    days: AtomicU64,
    flags: AtomicU64,
}
static CHANGED: Changed = Changed {
    looks: AtomicU64::new(0),
    holds: AtomicU64::new(0),
    measured: AtomicU64::new(0),
    days: AtomicU64::new(0),
    flags: AtomicU64::new(0),
};

fn counts() -> Option<String> {
    let [looks, holds, measured, days, flags] =
        [&CHANGED.looks, &CHANGED.holds, &CHANGED.measured, &CHANGED.days, &CHANGED.flags].map(|c| c.load(Relaxed));
    (looks + holds + measured + days + flags > 0).then(|| {
        format!("weather: {looks} looks moved by the time offset, {holds} hold ends moved to the calendar's day, {measured} measured from the calendar's clock, {days} times the day before day 0, {flags} lasting flags cleared")
    })
}

/// Puts in what the switch asks for and says so in the log: what to report, if anything.
///
/// # Safety
/// `base` is the mapped title executable that `sites` belong to; no title code is running.
pub(super) unsafe fn start(base: usize, sites: Option<&'static WeatherFix>) -> Option<Counts> {
    let mode = wanted();
    // SAFETY: from the contract.
    let install = |sites| unsafe { install(base, sites) };
    put_in("weather schedule fix", "VICTORY_WEATHER_FIX", mode, sites, install).then_some(counts)
}

/// # Safety
/// `base` is the mapped image `sites` belong to; none of its code is running.
unsafe fn install(base: usize, sites: &'static WeatherFix) -> Result<(), &'static str> {
    TITLE.set(base, sites);
    let calls = [
        (&sites.release_look, look_seconds_ahead as *const () as usize),
        (&sites.release_second_look, look_seconds_ahead as *const () as usize),
        (&sites.look_ahead, look_hours_ahead as *const () as usize),
        (&sites.hold_date, hold_date as *const () as usize),
        (&sites.hold_compare, hold_compare as *const () as usize),
        (&sites.day_before, day_before as *const () as usize),
        (&sites.clear_lasting, clear_lasting as *const () as usize),
    ];
    // SAFETY: from the contract; each function below has its call's type.
    unsafe { redirect(base, &calls) }
}

/// Reads one of the title's variables.
///
/// # Safety
/// `at` is a variable of type `T` of the mapped title.
unsafe fn read<T: Copy>(at: usize) -> T {
    // SAFETY: from the contract. Volatile, because the title's own threads may write it meanwhile; its
    // own code reads these here without a lock too.
    unsafe { (at as *const T).read_volatile() }
}

/// The time offset, as a part of a day.
fn time_offset() -> f32 {
    let (base, sites) = TITLE.get();
    // SAFETY: the title's `f32`.
    unsafe { read(base + sites.time_offset) }
}

/// The time offset in seconds, cut to whole ones as the title's own check of the hold does.
fn time_offset_seconds() -> i32 {
    (time_offset() * 86400.0) as i32
}

/// The calendar's now: the world clock moved by both offsets, in the order of the hold's check.
fn calendar_now() -> Date {
    let (base, sites) = TITLE.get();
    // SAFETY: the title's world clock and day offset; the two functions move the date they are given
    // (rcx) by days or seconds (edx).
    unsafe {
        let mut now: Date = read(base + sites.clock);
        let add_days: extern "system" fn(*mut Date, i32) = std::mem::transmute(base + sites.add_days);
        let add_seconds: extern "system" fn(*mut Date, i32) = std::mem::transmute(base + sites.release_look.target);
        add_days(&mut now, read(base + sites.day_offset));
        add_seconds(&mut now, time_offset_seconds());
        now
    }
}

/// In place of "add seconds" before the release's looks into the calendar: the time offset too. (The
/// look itself adds the day offset.)
extern "system" fn look_seconds_ahead(date: *mut Date, seconds: i32) {
    let (base, sites) = TITLE.get();
    let offset = time_offset_seconds();
    if offset != 0 {
        CHANGED.looks.fetch_add(1, Relaxed);
    }
    // SAFETY: the function this call went to, with its own arguments.
    unsafe {
        let add_seconds: extern "system" fn(*mut Date, i32) = std::mem::transmute(base + sites.release_look.target);
        add_seconds(date, seconds.wrapping_add(offset));
    }
}

/// In place of the look "in `hours` hours": the time offset too, as the normal update has it.
extern "system" fn look_hours_ahead(hours: f32, scratch: *mut u8, out: *mut u8) {
    let (base, sites) = TITLE.get();
    let offset = time_offset() * 24.0;
    if offset != 0.0 {
        CHANGED.looks.fetch_add(1, Relaxed);
    }
    // SAFETY: the function this call went to, with its own arguments.
    unsafe {
        let look: extern "system" fn(f32, *mut u8, *mut u8) = std::mem::transmute(base + sites.look_ahead.target);
        look(offset + hours, scratch, out);
    }
}

/// In place of "today with this time of day" for the hold's end: today as the calendar has it.
extern "system" fn hold_date(out: *mut Date, time: *const u8) -> *mut Date {
    let (base, sites) = TITLE.get();
    let [_, day, month, year, ..] = calendar_now();
    // SAFETY: the function this call went to, with its own arguments; then the title's function that
    // sets a date (rcx) to a day, month and year. `out` is the caller's date, 4-aligned.
    unsafe {
        let today_at: extern "system" fn(*mut Date, *const u8) -> *mut Date =
            std::mem::transmute(base + sites.hold_date.target);
        let set_date: extern "system" fn(*mut Date, u32, u32, u32) = std::mem::transmute(base + sites.set_date);
        today_at(out, time);
        let [_, d, m, y, ..] = *out;
        if [d, m, y] != [day, month, year] {
            CHANGED.holds.fetch_add(1, Relaxed);
            set_date(out, day, month, year);
        }
    }
    out
}

/// In place of "how far is the hold's end from the clock" (below 0: a day later): from the
/// calendar's now.
extern "system" fn hold_compare(clock: *const Date, hold: *const Date) -> i32 {
    let (base, sites) = TITLE.get();
    let now = calendar_now();
    // SAFETY: the clock as the title passes it; the function this call went to, with a date of ours
    // in place of it.
    unsafe {
        if now != read::<Date>(clock as usize) {
            CHANGED.measured.fetch_add(1, Relaxed);
        }
        let seconds_from: extern "system" fn(*const Date, *const Date) -> i32 =
            std::mem::transmute(base + sites.hold_compare.target);
        seconds_from(&now, hold)
    }
}

/// A day of the calendar: which rule, which of its lists, which day of that list.
#[repr(C)]
struct Day {
    rule: u32,
    list: u32,
    day: u32,
}

/// One of the calendar's rules.
#[repr(C)]
struct Rule {
    _a: u64,
    lists: *const List,
    _b: u64,
}

/// One list of a rule: its days, and how many.
#[repr(C)]
struct List {
    _a: u64,
    days: *const u32,
    len: u16,
    _b: [u16; 11],
}
const _: () = assert!(size_of::<Rule>() == 24 && size_of::<List>() == 40, "the title's steps from one to the next");

/// In place of "the day before": before day 0 comes the list's last day.
extern "system" fn day_before(day: *const Day) -> usize {
    let (base, sites) = TITLE.get();
    // SAFETY: the function this call went to, with its own argument or a copy of it. The list is the
    // one that function reads, found the same way.
    unsafe {
        let before: extern "system" fn(*const Day) -> usize = std::mem::transmute(base + sites.day_before.target);
        let Day { rule, list, day: today } = *day;
        if today != 0 {
            return before(day);
        }
        let rules: *const Rule = read(base + sites.calendar_rules);
        let lists = (*rules.add(rule as usize)).lists;
        let days = (*lists.add(list as usize)).len;
        CHANGED.days.fetch_add(1, Relaxed);
        before(&Day { rule, list, day: days.into() })
    }
}

/// In place of "clear the lasting weather": with none forced, the flag goes too.
extern "system" fn clear_lasting() {
    let (base, sites) = TITLE.get();
    // SAFETY: the title's forced weather (below 0: none) and flag, under the lock its caller holds;
    // else the function this call went to.
    unsafe {
        if read::<i32>(base + sites.forced) >= 0 {
            let clear: extern "system" fn() = std::mem::transmute(base + sites.clear_lasting.target);
            return clear();
        }
        let flag = (base + sites.lasting) as *mut u8;
        if flag.read_volatile() != 0 {
            CHANGED.flags.fetch_add(1, Relaxed);
            flag.write_volatile(0);
        }
    }
}

#[cfg(test)]
#[path = "weather_tests.rs"]
mod tests;
