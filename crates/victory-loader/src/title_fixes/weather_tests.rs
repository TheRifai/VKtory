//! The weather schedule. What the fix does is checked on the title's own functions, when the
//! executable is there (`realtitle`), with a calendar of our own.

use super::*;
use crate::title_fixes::realtitle::{self, RealTitle};
use crate::title_fixes::testimage::{goes_to, off_writes_nothing, refuses_every_changed_byte, with_stock_bytes};
use std::sync::Mutex;

/// `install` sets where the fix finds the title, one for the process: one test at a time.
static ONE: Mutex<()> = Mutex::new(());

fn sites() -> &'static WeatherFix {
    victory_sites::BUILDS[0].weather.as_ref().unwrap()
}

#[test]
fn one_changed_byte_and_nothing_is_written() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let stock = sites().calls().map(|c| (c.rva, &c.bytes[..]));
    // SAFETY: made-up images with this build's calls.
    off_writes_nothing(&stock, |base| unsafe { start(base, Some(sites())) });
    // SAFETY: as above.
    refuses_every_changed_byte(&stock, |base| unsafe { install(base, sites()) });
}

/// With a weather forced, clearing is the title's own business.
#[test]
fn clearing_a_forced_weather_stays_the_titles() {
    static CLEARED: AtomicU64 = AtomicU64::new(0);
    extern "system" fn clear() {
        CLEARED.fetch_add(1, Relaxed);
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let s = sites();
    let mut jump = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [clear]
    jump.extend((clear as *const () as u64).to_le_bytes());
    let mut parts: Vec<(usize, &[u8])> = s.calls().map(|c| (c.rva, &c.bytes[..])).to_vec();
    parts.extend([(s.clear_lasting.target, &jump[..]), (s.forced, &[7, 0, 0, 0]), (s.lasting, &[1])]);
    let image = with_stock_bytes(&parts);
    // SAFETY: `image` has this build's calls, and nothing runs in it; the call takes nothing.
    unsafe {
        install(image.base(), s).unwrap();
        let clear: extern "system" fn() = std::mem::transmute(goes_to(image.base(), s.clear_lasting.rva));
        clear();
    }
    assert_eq!(CLEARED.load(Relaxed), 1);
    assert_eq!(image.read(s.lasting, 1), [1], "the flag is left to the title's function");
}

/// Both are called through the first one's target.
#[test]
fn the_release_s_two_looks_call_one_function() {
    assert_eq!(sites().release_look.target, sites().release_second_look.target);
}

/// The title's functions and variables that only these tests use, from the image base.
mod at {
    pub const LOOK_AHEAD: usize = 0x2370e40;
    pub const RELEASE: usize = 0x2371b40;
    pub const HOLD_IS_OVER: usize = 0x23710a0;
    /// The calendar: its days, then which rule, list and day it is in now.
    pub const DAYS: usize = 0xab46528;
    pub const NOW: usize = 0xab46548;
    /// How much of a stretch of weather the change to it takes.
    pub const CHANGE_PART: usize = 0xab4651c;
    /// A forced weather: the running change (its weather, how long, how long it has run), whether a
    /// hold comes after it, how long the change back takes, the hold's end.
    pub const CHANGE_TO: usize = 0xab461b0;
    pub const CHANGE_LENGTH: usize = 0xab461b4;
    pub const CHANGE_RUN: usize = 0xab461b8;
    pub const BACK_LENGTH: usize = 0xab461c0;
    pub const HOLD_AFTER: usize = 0xab461c6;
    pub const HOLD_END: usize = 0xab461c8;
    /// Milliseconds a minute of the world takes; where in the change back to look first.
    pub const MINUTE_MS: usize = 0x7f028e4;
    pub const LOOK_PART: usize = 0xab49e78;
}

/// One day of the calendar, as the title keeps it (80 bytes).
#[repr(C)]
struct CalendarDay {
    _a: [u64; 3],
    weathers: u64,
    weather_ids: *const u32,
    _b: u64,
    ends_at: *const f32,
    ends: u64,
    _c: [u64; 2],
}

/// A calendar of three days, day after day; each day has four stretches of 6 hours, with the
/// weathers 11 to 14, 21 to 24 and 31 to 34. 2020-06-16 is its day 0.
fn put_calendar(t: &RealTitle) {
    static ENDS: [f32; 4] = [0.25, 0.5, 0.75, 1.0];
    static IDS: [[u32; 4]; 3] = [[11, 12, 13, 14], [21, 22, 23, 24], [31, 32, 33, 34]];
    static ORDER: [u32; 3] = [0, 1, 2];
    let days: Vec<CalendarDay> = IDS
        .iter()
        .map(|ids| CalendarDay {
            _a: [0; 3],
            weathers: 4,
            weather_ids: ids.as_ptr(),
            _b: 4,
            ends_at: ENDS.as_ptr(),
            ends: 4,
            _c: [0; 2],
        })
        .collect();
    let list = Box::leak(Box::new(List { _a: 0, days: ORDER.as_ptr(), len: 3, _b: [0; 11] }));
    let rule = Box::leak(Box::new(Rule { _a: 0, lists: list, _b: 1 }));
    t.write(at::DAYS, days.leak().as_ptr());
    t.write(sites().calendar_rules, std::ptr::from_ref(rule));
    t.write(at::NOW, [0u32; 3]);
    t.write(at::CHANGE_PART, 0.5f32);
}

/// The world clock (June 2020, the title counts months from 0) and the calendar's offsets.
fn set_clock(t: &RealTitle, day: u32, (hours, minutes): (u32, u32), day_offset: i32, time_offset: f32) {
    let clock: Date = [0, day, 5, 2020, hours, minutes, 0, 0];
    t.write(sites().clock, clock);
    t.write(sites().day_offset, day_offset);
    t.write(sites().time_offset, time_offset);
    t.write(sites().forced, -1);
}

/// The look "in `hours` hours": (the weather before, the weather).
fn look(t: &RealTitle, hours: f32) -> (u32, u32) {
    let mut out = [0u32; 4];
    // SAFETY: the title's function: hours, where to write what it found.
    unsafe {
        let look: extern "system" fn(f32, *mut [u32; 4]) = std::mem::transmute(t.base + at::LOOK_AHEAD);
        look(hours, &mut out);
    }
    (out[0], out[1])
}

/// The title's normal update: its look (the call at +0x2370ff2, with the argument it has there).
fn update(t: &RealTitle) -> (u32, u32) {
    let hours = t.read::<f32>(sites().time_offset) * 24.0;
    let (mut day, mut out) = ([0u32; 4], [0u32; 4]);
    // SAFETY: the title's function: hours, where to write the day and the weathers it found.
    unsafe {
        let look: extern "system" fn(f32, *mut [u32; 4], *mut [u32; 4]) = std::mem::transmute(t.base + sites().look_ahead.target);
        look(hours, &mut day, &mut out);
    }
    (out[0], out[1])
}

/// Runs the release of a forced weather whose change back takes ten minutes of the world: the hold's
/// end in seconds since 1970, 0 for none.
fn release(t: &RealTitle, look_part: f32) -> i32 {
    t.write(at::CHANGE_TO, 99u32);
    t.write(at::CHANGE_LENGTH, 1.0f32);
    t.write(at::CHANGE_RUN, 0.0f32);
    t.write(sites().lasting, 1u8);
    t.write(at::HOLD_AFTER, 1u8);
    t.write(at::HOLD_END, 0i32);
    t.write(at::BACK_LENGTH, 600.0f32);
    t.write(at::MINUTE_MS, 60_000u32);
    t.write(at::LOOK_PART, look_part);
    // SAFETY: the title's function; it works on the variables above.
    unsafe {
        let release: extern "system" fn(u32) -> u32 = std::mem::transmute(t.base + at::RELEASE);
        release(1);
    }
    t.read(at::HOLD_END)
}

/// Whether the title takes the hold for over at that world clock.
fn is_over(t: &RealTitle, day: u32, time: (u32, u32), day_offset: i32, time_offset: f32) -> bool {
    set_clock(t, day, time, day_offset, time_offset);
    // SAFETY: the title's check: the clock's address.
    unsafe {
        let is_over: extern "system" fn(usize) -> u8 = std::mem::transmute(t.base + at::HOLD_IS_OVER);
        is_over(t.base + sites().clock) != 0
    }
}

/// The lasting flag after "clear the lasting weather", with none forced.
fn flag_after_clear(t: &RealTitle) -> u8 {
    t.write(sites().forced, -1);
    t.write(sites().lasting, 1u8);
    // SAFETY: where the script command's call goes; it takes nothing.
    unsafe {
        let clear: extern "system" fn() = std::mem::transmute(goes_to(t.base, sites().clear_lasting.rva));
        clear();
    }
    t.read(sites().lasting)
}

/// 2020-06-`day` at `hours` in seconds since 1970 (2020-06-01 is 1590969600).
fn june(day: i32, hours: i32) -> i32 {
    1_590_969_600 + (day - 1) * 86_400 + hours * 3_600
}

/// One test, because the title's variables and its patched code are one for the process.
#[test]
fn the_calendar_takes_over_at_the_right_time() {
    let Some(t) = realtitle::get() else { return };
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    put_calendar(t);

    // The title's "add seconds" goes over more than one day, as a look with a time offset may.
    for (seconds, day, time) in [(86_568, 17, [6, 2, 48]), (200_000, 18, [13, 33, 20]), (-90_000, 15, [5, 0, 0])] {
        let mut date: Date = [0, 16, 5, 2020, 6, 0, 0, 0];
        // SAFETY: the title's function: a date, seconds.
        unsafe {
            let add: extern "system" fn(*mut Date, i32) = std::mem::transmute(t.base + sites().release_look.target);
            add(&mut date, seconds);
        }
        assert_eq!((date[1], &date[4..7]), (day, &time[..]), "{seconds} seconds");
    }

    // Stock: the four mistakes are there.
    set_clock(t, 16, (6, 30), 3, 0.0);
    assert_eq!(release(t, 1.0), june(16, 9), "the hold's end is on the clock's day, not the calendar's");
    assert!(is_over(t, 16, (6, 31), 3, 0.0), "so with +3 days it is over at once");
    assert!(!is_over(t, 18, (6, 30), -3, 0.0), "and with -3 days it lasts");
    set_clock(t, 16, (23, 30), 0, 0.0625);
    assert_eq!(look(t, 0.0).1, 14, "a look leaves the time offset out");
    set_clock(t, 16, (1, 0), 0, 0.0);
    assert_eq!(look(t, 0.0), (14, 11), "the day before day 0 is day 0 itself");
    assert_eq!(flag_after_clear(t), 1, "the lasting flag stays");

    // SAFETY: the mapped executable of this build; none of its code runs now.
    unsafe { install(t.base, t.build.weather.as_ref().unwrap()) }.unwrap();

    // The hold ends at 9:00 of the calendar's day: half of the stretch from 6 to 12.
    for (offset, calendar_day) in [(-3, 13), (0, 16), (3, 19)] {
        for look_part in [1.0, 0.5] {
            set_clock(t, 16, (6, 30), offset, 0.0);
            assert_eq!(release(t, look_part), june(calendar_day, 9), "{offset} days, look at {look_part}");
            assert!(!is_over(t, 16, (8, 59), offset, 0.0), "{offset} days, before");
            assert!(is_over(t, 16, (9, 1), offset, 0.0), "{offset} days, after");
        }
    }
    // With the time offset (1.5 hours) the calendar is at 1:00 the next day: half of 0 to 6 is 3:00.
    for look_part in [1.0, 0.5] {
        set_clock(t, 16, (23, 30), 0, 0.0625);
        assert_eq!(release(t, look_part), june(17, 3), "look at {look_part}");
        assert!(!is_over(t, 17, (1, 29), 0, 0.0625));
        assert!(is_over(t, 17, (1, 31), 0, 0.0625));
    }
    // With -1.5 hours it is at 6:30 of the same day.
    for look_part in [1.0, 0.5] {
        set_clock(t, 16, (8, 0), 0, -0.0625);
        assert_eq!(release(t, look_part), june(16, 9), "behind the clock, look at {look_part}");
        assert!(!is_over(t, 16, (10, 29), 0, -0.0625));
        assert!(is_over(t, 16, (10, 31), 0, -0.0625));
    }
    // Both offsets, also against each other and over midnight: (clock, offsets, the hold's end on the
    // calendar, the clock's time just before and after it).
    for ((hour, minute), days, part, end, (last, first)) in [
        ((8, 0), 3, -0.0625, june(19, 9), ((16, (10, 29)), (16, (10, 31)))),
        ((5, 0), -3, 0.0625, june(13, 9), ((16, (7, 29)), (16, (7, 31)))),
        ((23, 30), -1, 0.0625, june(16, 3), ((17, (1, 29)), (17, (1, 31)))),
    ] {
        set_clock(t, 16, (hour, minute), days, part);
        assert_eq!(release(t, 1.0), end, "{days} days and {part}");
        assert!(!is_over(t, last.0, last.1, days, part), "{days} days and {part}, before");
        assert!(is_over(t, first.0, first.1, days, part), "{days} days and {part}, after");
    }
    // A hold that ends after midnight: from 23:50 the look is at 0:00, so its end is 3:00 tomorrow.
    set_clock(t, 16, (23, 50), 0, 0.0);
    assert_eq!(release(t, 1.0), june(17, 3), "over midnight");

    // Looks: (clock, time offset, hours ahead) and the weather at that moment of the calendar.
    for (day, time, offset, ahead, weather) in [
        (16, (23, 30), 0.0625, 0.0, 21), // 1:00 on the 17th
        (16, (23, 30), 0.0625, 5.0, 22), // 6:00
        (16, (23, 30), 0.0, 0.0, 14),
        (16, (23, 30), 0.0, 1.0, 21), // 0:30
        (17, (0, 10), -0.0625, 0.0, 14), // 22:40 on the 16th
        (17, (0, 10), -0.0625, 5.0, 21), // 3:40
        (17, (0, 10), 0.0, 1.0, 21),
    ] {
        set_clock(t, day, time, 0, offset);
        assert_eq!(look(t, ahead).1, weather, "{day}th {time:?}, offset {offset}, in {ahead} h");
    }

    // A look h hours ahead finds what the normal update finds when the clock has come that far.
    for (day, hour, minute) in [(16, 23, 30), (17, 0, 10)] {
        for offset in [-0.1, 0.0, 0.1] {
            for ahead in [0, 1, 5] {
                set_clock(t, day, (hour, minute), 0, offset);
                let found = look(t, ahead as f32);
                set_clock(t, day + (hour + ahead) / 24, ((hour + ahead) % 24, minute), 0, offset);
                assert_eq!(found, update(t), "{day}th {hour}:{minute}, offset {offset}, in {ahead} h");
            }
        }
    }

    // The weather before the first one of a day is the last one of the day before.
    for (day, before) in [(16, 34), (17, 14), (18, 24)] {
        set_clock(t, day, (1, 0), 0, 0.0);
        assert_eq!(look(t, 0.0).0, before, "{day}th");
    }

    assert_eq!(flag_after_clear(t), 0);
    let words = counts().unwrap();
    assert!(words.contains(" 1 lasting flags cleared"), "{words}");
}
