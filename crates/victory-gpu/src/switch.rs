//! Parsed `VICTORY_*` switches and the `toggled!` convenience macro.

use std::env::VarError;
#[cfg(windows)]
use victory_core::env::{Switch, SwitchCheck, validate_switches as validate_switch_list};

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

/// Validates the switches used by victory-gpu before the title is read.
/// An injected lookup checks values without changing their startup cache.
pub fn validate_switches(
    lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let switches: [&dyn SwitchCheck; 1] = [&VIEW_THREADS];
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
