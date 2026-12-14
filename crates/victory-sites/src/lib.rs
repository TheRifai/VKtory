//! Everything in the codebase that knows the title's binary, per build: the build key, the code
//! patches the loader applies, and the hook sites. Data only, no dependencies.
//!
//! The goal is that nothing knows the title's binary (docs/TASKS.md, "No game-specific code,
//! patches or hacks"). What is still needed sits here and nowhere else, so deleting this crate is
//! the whole cleanup. What may be stored (per-build offsets under names we choose, short byte
//! signatures): docs/asset-policy.md.

mod b1_0_2_1;
mod title_fixes;

pub use title_fixes::Call;

pub use title_fixes::TintLookup;

pub use title_fixes::WeatherFix;

pub use title_fixes::RainRange;

pub use title_fixes::{BlockTaker, FrameBlocks};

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

    /// The tint lookup that never stops (`VICTORY_TINT_FIX`, off by default).
    pub tint_lookup: Option<TintLookup>,

    /// The weather schedule that gets stuck (`VICTORY_WEATHER_FIX`, off by default).
    pub weather: Option<WeatherFix>,

    /// The rain's height range (`VICTORY_RAIN_RANGE`, off by default).
    pub rain_range: Option<RainRange>,

    /// The frame's blocks of view descriptors (`VICTORY_FRAME_BLOCKS`, off by default).
    pub frame_blocks: Option<FrameBlocks>,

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

    /// Every call the title fixes redirect.
    fn fix_calls(b: &Build) -> Vec<&Call> {
        let mut calls = Vec::new();
        calls.extend(b.weather.iter().flat_map(|w| w.calls()));

        calls.extend(b.rain_range.iter().flat_map(|r| r.calls()));

        calls.extend(b.frame_blocks.iter().flat_map(|f| f.calls()));

        calls
    }

    #[test]
    fn title_fix_calls_go_to_their_targets() {
        for b in BUILDS {
            for c in fix_calls(b) {
                assert_eq!(c.goes_to(), Some(c.target), "{}: {} at {:#x}", b.label, c.what, c.rva);
            }
        }
    }

    /// The step of the tint lookup is `inc eax` and a jump to the loop's head.
    #[test]
    fn the_tint_step_goes_back_to_the_head() {
        for t in BUILDS.iter().filter_map(|b| b.tint_lookup.as_ref()) {
            let [0xff, 0xc0, jump @ ..] = t.step_bytes else { panic!("no inc eax") };
            let jump = Call { what: "", rva: t.step + 2, bytes: [0xe8, jump[1], jump[2], jump[3], jump[4]], target: 0 };
            assert_eq!(t.step_bytes[2], 0xe9);
            assert_eq!(jump.goes_to(), Some(t.head));
            assert_eq!(t.exit_bytes.last(), Some(&0xc3));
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
            ranges.extend(b.tint_lookup.iter().map(|t| ("tint lookup: step", (t.step, t.step_bytes.len()))));
            ranges.extend(fix_calls(b).iter().map(|c| (c.what, (c.rva, c.bytes.len()))));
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
