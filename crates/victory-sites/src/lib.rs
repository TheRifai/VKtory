//! Everything in the codebase that knows the title's binary, per build: the build key, the code
//! patches the loader applies, and the hook sites. Data only, no dependencies.
//!
//! The goal is that nothing knows the title's binary (docs/TASKS.md, "No game-specific code,
//! patches or hacks"). What is still needed sits here and nowhere else, so deleting this crate is
//! the whole cleanup. What may be stored (per-build offsets under names we choose, short byte
//! signatures): docs/asset-policy.md.

mod b1_0_2_1;

/// One build of the title executable we have facts for.
#[derive(Debug)]
pub struct Build {
    /// Our own label.
    pub label: &'static str,
    /// The first 16 hex digits (lowercase) of the BLAKE3 of the original executable.
    pub key: &'static str,
    /// The title's watchdog, disarmed on every run (victory-loader `hooks.rs`).
    pub watchdog: &'static [Patch<'static>],
    /// The range allocator fixes, applied unless `VICTORY_ALLOC_LOCK=0` (victory-loader `hooks.rs`).
    pub range_allocator: Option<RangeAllocator>,
    /// The title's frame rate and clocks (`VICTORY_FRAME_RATE`, `VICTORY_CLOCK_LOG`; victory-loader
    /// `frame_rate.rs`).
    pub frame_rate: Option<FrameRate>,
    /// Functions the diagnostics hook engine may count (`VICTORY_HOOKS`).
    pub sites: &'static [Site],
}

/// One code patch: `rva` must hold exactly `expect` before `new` is written. The tables here are
/// `Patch<'static>`; the loader builds one at run time for bytes it computes (a call to its stub).
#[derive(Debug)]
pub struct Patch<'a> {
    pub what: &'static str,
    pub rva: usize,
    pub expect: &'a [u8],
    pub new: &'a [u8],
}

/// Where the range allocator fixes act (the fixes themselves and why: victory-loader `hooks.rs`,
/// `alloc_lock`). Offsets are from the image base.
#[derive(Debug)]
pub struct RangeAllocator {
    /// `is_free_node`'s `je` after the sentinel test, made `jbe`.
    pub free_test: Patch<'static>,
    /// The only `call` to `target`; it is sent to the loader's lock stub instead.
    pub call: usize,
    /// The log label of that call's patch.
    pub call_what: &'static str,
    /// The bytes of that `call rel32`.
    pub call_bytes: [u8; 5],
    /// The function run under the lock: checks a slot's sizes, then frees and allocates its ranges.
    pub target: usize,
    /// The allocator's lock object.
    pub lock: usize,
    /// Takes the lock: the object's address in rcx; recursive.
    pub take: usize,
    /// Drops the lock: the object's address in rcx.
    pub drop: usize,
}

impl RangeAllocator {
    /// The `call` site as a byte range, for overlap checks: (rva, length).
    pub fn call_range(&self) -> (usize, usize) {
        (self.call, self.call_bytes.len())
    }
}

/// A stretch of code that must hold exactly `bytes` before anything in it is changed.
#[derive(Debug)]
pub struct Window {
    pub what: &'static str,
    pub rva: usize,
    pub bytes: &'static [u8],
}

/// Where the title takes its frame rate and its clock's shortest step from, and its clocks (the change
/// itself and why: victory-loader `frame_rate.rs`). Offsets are from the image base.
#[derive(Debug)]
pub struct FrameRate {
    /// The two reads of the frame-rate setting that make the title's frame time. Each begins with a
    /// six-byte load of the setting into eax.
    pub reads: [Window; 2],
    /// The test and read of the setting that make the rate of the shortest step, up to and with the
    /// five-byte conversion of rax to a float.
    pub step: Window,
    /// The shortest step, in seconds (f32).
    pub shortest_step: usize,
    /// The game's timer: it stops in a pause, and its steps are kept between the shortest and 1/15 s.
    /// Milliseconds (u32), then its number of steps (u32).
    pub game_timer: usize,
    /// As `game_timer`, with the measured time as its step, unlimited.
    pub unlimited_timer: usize,
    /// The world's date and time, eight u32: weekday, day, month, year, hours, minutes, seconds,
    /// milliseconds.
    pub world_clock: usize,
}

impl FrameRate {
    /// All three stretches of code.
    pub fn windows(&self) -> [&Window; 3] {
        [&self.reads[0], &self.reads[1], &self.step]
    }
}

/// One function entry the hook engine can count. The engine checks `entry` in memory, decodes the
/// first `displaced` bytes, and puts a 5-byte jump to its relay there.
#[derive(Debug)]
pub struct Site {
    /// Our own name; `VICTORY_HOOKS` lists these.
    pub name: &'static str,
    pub rva: usize,
    /// The bytes expected at `rva` (at least `displaced` of them).
    pub entry: &'static [u8],
    /// How many bytes the jump displaces: the first instruction boundary at or past 5 bytes.
    pub displaced: usize,
    /// What the function does, in one line.
    pub role: &'static str,
    /// When and how the site was checked (our index, our disassembly, the offline checker).
    pub checked: &'static str,
    /// Who answers for it.
    pub owner: &'static str,
    /// Why it is counted.
    pub reason: &'static str,
    /// When it is removed.
    pub removal: &'static str,
}

/// Every build we have facts for.
pub static BUILDS: &[Build] = &[b1_0_2_1::BUILD];

/// The build whose key starts the hex BLAKE3 of an executable, if we know it.
pub fn build(hash_hex: &str) -> Option<&'static Build> {
    BUILDS.iter().find(|b| b.is(hash_hex))
}

impl Build {
    /// Whether the executable whose BLAKE3 is `hash_hex` (lowercase hex) is this build.
    pub fn is(&self, hash_hex: &str) -> bool {
        hash_hex.starts_with(self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlap(a: (usize, usize), b: (usize, usize)) -> bool {
        a.0 < b.0 + b.1 && b.0 < a.0 + a.1
    }

    #[test]
    fn keys_are_16_lowercase_hex_digits_and_unique() {
        for (i, b) in BUILDS.iter().enumerate() {
            assert_eq!(b.key.len(), 16, "{}", b.label);
            assert!(b.key.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)), "{}", b.label);
            assert!(BUILDS[..i].iter().all(|o| o.key != b.key), "{} listed twice", b.key);
        }
    }

    #[test]
    fn patches_replace_as_many_bytes_as_they_expect() {
        for b in BUILDS {
            for p in b.watchdog.iter().chain(b.range_allocator.as_ref().map(|r| &r.free_test)) {
                assert!(!p.expect.is_empty(), "{}", p.what);
                assert_eq!(p.expect.len(), p.new.len(), "{}", p.what);
                assert_ne!(p.expect, p.new, "{}: changes nothing", p.what);
            }
        }
    }

    /// The allocator's `call` bytes are a `call rel32` to `target`, and the other offsets are distinct.
    #[test]
    fn range_allocator_call_goes_to_its_target() {
        for b in BUILDS {
            let Some(r) = &b.range_allocator else { continue };
            assert_eq!(r.call_bytes[0], 0xe8, "{}", b.label);
            let rel = i32::from_le_bytes(r.call_bytes[1..].try_into().unwrap());
            assert_eq!((r.call + 5).checked_add_signed(rel as isize), Some(r.target), "{}", b.label);
            let all = [r.free_test.rva, r.call, r.target, r.lock, r.take, r.drop];
            for (i, v) in all.iter().enumerate() {
                assert!(!all[..i].contains(v), "{}: {v:#x} listed twice", b.label);
            }
        }
    }

    #[test]
    fn site_records_are_complete() {
        for b in BUILDS {
            for (i, s) in b.sites.iter().enumerate() {
                assert!(b.sites[..i].iter().all(|o| o.name != s.name), "{}: {} listed twice", b.label, s.name);
                assert!(!s.name.is_empty() && !s.name.contains([',', ' ']), "{:?}: not a list name", s.name);
                assert!(s.displaced >= 5, "{}: a 5-byte jump displaces at least 5 bytes", s.name);
                assert!(s.entry.len() >= s.displaced, "{}: entry bytes shorter than what is displaced", s.name);
                for (what, text) in [("role", s.role), ("checked", s.checked), ("owner", s.owner), ("reason", s.reason), ("removal", s.removal)] {
                    assert!(!text.trim().is_empty(), "{}: {what} is empty", s.name);
                }
            }
        }
    }

    #[test]
    fn nothing_overlaps() {
        for b in BUILDS {
            let mut ranges: Vec<(&str, (usize, usize))> = b.watchdog.iter().map(|p| (p.what, (p.rva, p.expect.len()))).collect();
            if let Some(r) = &b.range_allocator {
                ranges.push((r.free_test.what, (r.free_test.rva, r.free_test.expect.len())));
                ranges.push((r.call_what, r.call_range()));
            }
            if let Some(f) = &b.frame_rate {
                ranges.extend(f.windows().map(|w| (w.what, (w.rva, w.bytes.len()))));
            }
            ranges.extend(b.sites.iter().map(|s| (s.name, (s.rva, s.displaced))));
            for (i, (name, r)) in ranges.iter().enumerate() {
                for (other, o) in &ranges[..i] {
                    assert!(!overlap(*r, *o), "{}: {name} overlaps {other}", b.label);
                }
            }
        }
    }

    #[test]
    fn build_is_found_by_hash_prefix() {
        let b = &BUILDS[0];
        assert!(std::ptr::eq(build(&format!("{}{}", b.key, "0".repeat(48))).unwrap(), b));
        assert!(build(&"0".repeat(64)).is_none());
    }
}
