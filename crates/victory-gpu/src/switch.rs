//! Parsed `VICTORY_*` switches and the `toggled!` convenience macro.

use std::env::VarError;
use victory_core::env::Switch;
#[cfg(windows)]
use victory_core::env::{SwitchCheck, validate_switches as validate_switch_list};

#[cfg(any(windows, test))]
const VIEW_THREADS_ENV: &str = "VICTORY_VIEW_THREADS";
// 16 is the earlier clamp's limit; nothing above it has been measured, so raise it only with a measurement.
#[cfg(any(windows, test))]
const MAX_VIEW_THREADS: usize = 16;

#[cfg(any(windows, test))]
fn parse_view_threads(s: &str) -> Result<usize, String> {
    s.parse::<usize>()
        .ok()
        .filter(|count| (1..=MAX_VIEW_THREADS).contains(count))
        .ok_or_else(|| format!("expected an integer from 1 to {MAX_VIEW_THREADS}"))
}

#[cfg(windows)]
fn default_view_threads() -> usize {
    crate::cores::scaled(6, 1)
}

// Owner: victory-gpu descriptor heap sync. An override makes worker-count
// comparisons reproducible. Remove it when heap mirroring no longer uses this pool.
#[cfg(windows)]
pub(crate) static VIEW_THREADS: Switch<usize> = Switch::new(
    VIEW_THREADS_ENV,
    default_view_threads,
    parse_view_threads,
);

// Owner: victory-gpu thread placement. Selects which threads ask for fast cores
// on mixed-core CPUs. Remove when automatic placement no longer needs an override.
// The thresholds in cores.rs use 0 through 3. Higher u32 values still enable all groups.
#[cfg(any(windows, test))]
pub(crate) static FAST_CORES: Switch<u32> = Switch::new(
    "VICTORY_FAST_CORES",
    || 2,
    |s| s.parse().map_err(|_| "expected an unsigned 32-bit integer".to_owned()),
);

// Owner: victory-gpu shader cache. Keys translations by source for comparisons
// with version keys. Remove when source-key comparisons are no longer needed.
#[cfg(any(windows, test))]
pub(crate) static SHADER_KEY: Switch<bool> = Switch::new(
    "VICTORY_SHADER_KEY",
    || false,
    |s| (s == "source").then_some(true).ok_or_else(|| "expected 'source'".to_owned()),
);

// Owner: live-CPU work. Marks omitted slot reads for vkback to verify that they
// would not change a descriptor or copy a depth twin (docs/learnings/vkback-live-cpu.md).
// Remove after rechecking the dedupe when the depth twins or descriptor path change.
#[cfg(any(windows, test))]
pub(crate) static VKBACK_DEDUPE: Switch<bool> = Switch::new(
    "VICTORY_VKBACK_DEDUPE",
    || false,
    |s| (s == "check").then_some(true).ok_or_else(|| "expected 'check'".to_owned()),
);

// Owner: victory-gpu write guards. Reduce repeat write faults by leaving a
// recently opened block writable briefly. Remove when the write tracker no
// longer needs a rest interval to avoid repeated faults.
#[cfg(any(windows, test))]
pub(crate) static GUARD_REST: Switch<std::time::Duration> = Switch::new(
    "VICTORY_GUARD_REST",
    || std::time::Duration::from_micros(3000),
    |s| {
        s.parse::<u64>()
            .ok()
            .filter(|&us| us != 1)
            .map(std::time::Duration::from_micros)
            .ok_or_else(|| "expected 0 (off) or a whole number of microseconds of at least 2".to_owned())
    },
);

// Owner: victory-gpu DXGI mode reporting. Override the dimensions reported
// to the title for display-mode checks. Remove when mode reporting uses the
// host display's dimensions and no longer needs the override.
pub(crate) static DISPLAY_MODE: Switch<(u32, u32)> = Switch::new(
    "VICTORY_DISPLAY_MODE",
    || (3840, 2160),
    |s| {
        // These ranges come from fork base a9b1784. Their source is unknown.
        // Confirm the bounds against documented console mode limits or mode lists
        // captured on the console with displays at and around both boundaries.
        const WIDTH: std::ops::RangeInclusive<u32> = 640..=7680;
        const HEIGHT: std::ops::RangeInclusive<u32> = 360..=4320;
        let size = s.split_once(['x', 'X']).and_then(|(w, h)| {
            Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
        });
        size.filter(|(w, h)| WIDTH.contains(w) && HEIGHT.contains(h))
            .ok_or_else(|| format!("expected WxH with width {WIDTH:?} and height {HEIGHT:?}"))
    },
);

// Owner: victory-gpu view table. `0` leaves the words no field covers in placed
// views' descriptions (`descriptor::clean`), for picture and speed comparisons.
// Remove once buffer views carry their size in the record (the other half of the
// table's growth, docs/learnings/view-table.md) and that change passed its checks.
pub(crate) static VIEW_CLEAN: Switch<bool> = Switch::new(
    "VICTORY_VIEW_CLEAN",
    || true,
    |s| match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err("expected 0 or 1".to_owned()),
    },
);

/// Validates the switches used by victory-gpu before the title is read.
/// An injected lookup checks values without changing their startup cache.
pub fn validate_switches(
    lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let switches: [&dyn SwitchCheck; 7] = [
            &VIEW_THREADS, &FAST_CORES, &SHADER_KEY, &VKBACK_DEDUPE, &GUARD_REST, &DISPLAY_MODE, &VIEW_CLEAN,
        ];
        validate_switch_list(&switches, lookup)
    }
    #[cfg(not(windows))]
    {
        let _ = lookup;
        Ok(())
    }
}

/// A switch that is on unless its variable is `0`, read once.
#[macro_export]
#[doc(hidden)]
macro_rules! toggled {
    ($name:literal) => {{
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os($name).is_none_or(|v| v != "0"))
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_core::env::parse_var;

    #[cfg(windows)]
    #[test]
    fn unset_preserves_the_scaled_default() {
        assert_eq!(
            VIEW_THREADS.parse_raw(Err(VarError::NotPresent)),
            Ok(crate::cores::scaled(6, 1))
        );
    }

    #[test]
    fn accepts_the_explicit_range() {
        for count in 1..=16 {
            assert_eq!(
                parse_var(VIEW_THREADS_ENV, Ok(format!("  {count}  ")), 6, parse_view_threads),
                Ok(count)
            );
        }
    }

    #[test]
    fn rejects_invalid_thread_counts() {
        for value in [
            "",
            "  ",
            "four",
            "0",
            "-1",
            "17",
            "64",
            "18446744073709551616",
        ] {
            let err = parse_var(VIEW_THREADS_ENV, Ok(value.into()), 6, parse_view_threads).unwrap_err();
            assert!(err.contains("VICTORY_VIEW_THREADS"), "{err}");
            assert!(err.contains(&format!("{value:?}")), "{err}");
            assert!(err.contains("from 1 to 16"), "{err}");
        }
    }

    #[test]
    fn fast_core_stage_preserves_the_full_unsigned_range() {
        assert_eq!(FAST_CORES.parse_raw(Err(VarError::NotPresent)), Ok(2));
        for stage in [0, 1, 2, 3, 4, u32::MAX] {
            assert_eq!(FAST_CORES.parse_raw(Ok(format!("  {stage}  "))), Ok(stage));
        }
        for bad in ["", "-1", "1.5", "four", "4294967296"] {
            let err = FAST_CORES.parse_raw(Ok(bad.into())).unwrap_err();
            assert!(err.contains("VICTORY_FAST_CORES") && err.contains(&format!("{bad:?}")), "{err}");
        }
    }

    #[test]
    fn view_clean_is_on_unless_switched_off() {
        assert_eq!(VIEW_CLEAN.parse_raw(Err(VarError::NotPresent)), Ok(true));
        assert_eq!(VIEW_CLEAN.parse_raw(Ok("0".into())), Ok(false));
        assert_eq!(VIEW_CLEAN.parse_raw(Ok("1".into())), Ok(true));
        for bad in ["", "off", "2"] {
            let err = VIEW_CLEAN.parse_raw(Ok(bad.into())).unwrap_err();
            assert!(err.contains("VICTORY_VIEW_CLEAN") && err.contains(&format!("{bad:?}")), "{err}");
        }
    }

    #[test]
    fn keyword_switches_keep_the_unset_defaults_and_accept_their_own_keyword() {
        for (switch, name, keyword, other) in [
            (&SHADER_KEY, "VICTORY_SHADER_KEY", "source", "check"),
            (&VKBACK_DEDUPE, "VICTORY_VKBACK_DEDUPE", "check", "source"),
        ] {
            assert_eq!(switch.parse_raw(Err(VarError::NotPresent)), Ok(false));
            assert_eq!(switch.parse_raw(Ok(keyword.into())), Ok(true));
            assert_eq!(switch.parse_raw(Ok(format!(" {keyword} "))), Ok(true));
            let uppercase = keyword.to_ascii_uppercase();
            for bad in ["", "0", "true", other, &uppercase] {
                let err = switch.parse_raw(Ok(bad.into())).unwrap_err();
                assert!(err.contains(name) && err.contains(&format!("{bad:?}")), "{err}");
            }
        }
    }

    #[test]
    fn guard_rest_accepts_off_and_counts_of_at_least_two_microseconds() {
        use std::time::Duration;

        assert_eq!(GUARD_REST.parse_raw(Err(VarError::NotPresent)), Ok(Duration::from_micros(3000)));
        for zero in ["0", " 0 ", "00", "+0"] {
            assert_eq!(GUARD_REST.parse_raw(Ok(zero.into())), Ok(Duration::ZERO), "{zero:?}");
        }
        for two in ["02", "+2"] {
            assert_eq!(GUARD_REST.parse_raw(Ok(two.into())), Ok(Duration::from_micros(2)), "{two:?}");
        }
        for us in [2, 3000, u64::MAX] {
            assert_eq!(GUARD_REST.parse_raw(Ok(format!(" {us} "))), Ok(Duration::from_micros(us)));
        }
        for bad in ["", "1", "01", "+1", "-2", "2.5", "off", "18446744073709551616"] {
            let err = GUARD_REST.parse_raw(Ok(bad.into())).unwrap_err();
            assert!(err.contains("VICTORY_GUARD_REST") && err.contains(&format!("{bad:?}")), "{err}");
        }
    }

    #[test]
    fn display_mode_checks_both_dimension_bounds() {
        assert_eq!(DISPLAY_MODE.parse_raw(Err(VarError::NotPresent)), Ok((3840, 2160)));
        for (text, size) in [
            ("640x360", (640, 360)),
            ("7680X4320", (7680, 4320)),
            (" 1920 X 1080 ", (1920, 1080)),
        ] {
            assert_eq!(DISPLAY_MODE.parse_raw(Ok(text.into())), Ok(size));
        }
        for bad in [
            "", "1080p", "1920x", "1920x1080x60", "-1920x1080",
            "639x360", "7681x2160", "640x359", "3840x4321", "4294967296x1080",
        ] {
            let err = DISPLAY_MODE.parse_raw(Ok(bad.into())).unwrap_err();
            assert!(err.contains("VICTORY_DISPLAY_MODE") && err.contains(&format!("{bad:?}")), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejects_non_unicode_values() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let value = OsString::from_wide(&[0xD800]);
        let err = VIEW_THREADS
            .parse_raw(Err(VarError::NotUnicode(value)))
            .unwrap_err();
        assert!(err.contains("VICTORY_VIEW_THREADS"), "{err}");
        assert!(err.contains("invalid UTF-8"), "{err}");
    }
}
