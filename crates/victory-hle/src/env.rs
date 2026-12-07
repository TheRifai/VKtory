//! Environment-switch parsing and startup validation for `victory-hle`
//! (AGENTS.md rule 2): an unset variable uses its default; a set value that
//! does not parse stops the start instead of silently falling back to the
//! default.

use std::env::VarError;
use std::sync::OnceLock;
use victory_core::env::parse_var;

/// One parsed `victory-hle` environment switch (AGENTS.md rule 2): holds the
/// variable name, default, parser and cached value in one place.
/// [`validate_switches`] populates every cached switch eagerly at startup so a
/// bad value stops the start before title threads, worker threads, or the unix
/// library exist.
pub(crate) struct Switch<T: 'static> {
    name: &'static str,
    default: fn() -> T,
    parse: fn(&str) -> Result<T, String>,
    slot: OnceLock<T>,
}

impl<T: 'static> Switch<T> {
    pub(crate) const fn new(
        name: &'static str,
        default: fn() -> T,
        parse: fn(&str) -> Result<T, String>,
    ) -> Self {
        Self {
            name,
            default,
            parse,
            slot: OnceLock::new(),
        }
    }

    /// Parses `raw` using this switch's name, default and parser (used by
    /// startup validation and unit tests directly, AGENTS.md rule 27).
    pub(crate) fn parse_raw(&self, raw: Result<String, VarError>) -> Result<T, String> {
        parse_var(self.name, raw, (self.default)(), self.parse)
    }

    /// Reads and parses from the process environment without caching.
    #[cfg(windows)]
    pub(crate) fn read_env(&self) -> Result<T, String> {
        self.parse_raw(std::env::var(self.name))
    }

    /// Reads from the process environment and caches the parsed value.
    pub(crate) fn init(&self) -> Result<&T, String> {
        if let Some(value) = self.slot.get() {
            return Ok(value);
        }
        let parsed = self.parse_raw(std::env::var(self.name))?;
        Ok(self.slot.get_or_init(|| parsed))
    }

    /// Returns the cached value (populated eagerly by [`validate_switches`]).
    pub(crate) fn get(&self) -> &T {
        self.init()
            .unwrap_or_else(|err| panic!("victory-hle switch not validated at startup: {err}"))
    }

    /// Validates this switch from `lookup` without mutating the cached slot.
    fn check_with(&self, lookup: &dyn Fn(&str) -> Result<String, VarError>) -> Result<T, String> {
        self.parse_raw(lookup(self.name))
    }
}

trait SwitchCheck {
    fn init_check(&self) -> Result<(), String>;
    fn lookup_check(&self, lookup: &dyn Fn(&str) -> Result<String, VarError>)
    -> Result<(), String>;
}

impl<T: 'static> SwitchCheck for Switch<T> {
    fn init_check(&self) -> Result<(), String> {
        self.init().map(|_| ())
    }

    fn lookup_check(
        &self,
        lookup: &dyn Fn(&str) -> Result<String, VarError>,
    ) -> Result<(), String> {
        self.check_with(lookup).map(|_| ())
    }
}

/// Parses a `0..=2` trace-level switch (`VICTORY_WALLS_TRACE`,
/// `VICTORY_DSTORAGE_TRACE`).
#[cfg(windows)]
pub(crate) fn parse_trace_level(s: &str) -> Result<u8, String> {
    s.parse::<u8>()
        .ok()
        .filter(|&level| level <= 2)
        .ok_or_else(|| "expected 0, 1, or 2".to_owned())
}

/// Parses `"auto"` (`None`) or an integer in `min..=max` (`Some(n)`).
#[cfg(windows)]
pub(crate) fn parse_auto_or_range(
    s: &str,
    min: usize,
    max: usize,
) -> Result<Option<usize>, String> {
    if s == "auto" {
        return Ok(None);
    }
    s.parse()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .map(Some)
        .ok_or_else(|| format!("expected 'auto' or {min}..={max}"))
}

fn run_validation(lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>) -> Result<(), String> {
    let mut errors = Vec::new();
    let mut check = |result: Result<(), String>| {
        if let Err(err) = result {
            errors.push(err);
        }
    };
    let check_cached = |switch: &dyn SwitchCheck| match lookup {
        Some(f) => switch.lookup_check(f),
        None => switch.init_check(),
    };

    check(check_cached(&crate::modules::dsp::GAIN_SWITCH));
    check(check_cached(&crate::modules::gameinput::HOST_PADS));
    check(check_cached(&crate::image_watch::WATCH));
    #[cfg(windows)]
    {
        check(victory_gpu::validate_view_threads(lookup));
        check(check_cached(&crate::modules::dstorage::IO));
        check(check_cached(&crate::modules::dstorage::WALLS_TRACE));
        check(check_cached(&crate::modules::dstorage::TRACE));
        check(check_cached(&crate::modules::dstorage::RETRIES));
        check(check_cached(&crate::modules::xmem::MAP_THREADS));
        check(check_cached(&crate::runtime::PROCESS_PRIORITY));
        check(match lookup {
            Some(f) => crate::modules::umem::SO_PATH.check_with(f).map(|_| ()),
            None => crate::modules::umem::SO_PATH.read_env().map(|_| ()),
        });
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    check(check_cached(&crate::modules::gameinput::host::KEYS));

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// Validates and caches every parsed `victory-hle` environment switch eagerly
/// at startup (AGENTS.md rule 2), before the title is loaded or worker threads
/// and the unix library are started.
pub fn validate_switches() -> Result<(), String> {
    run_validation(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_switches_with(
        lookup: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<(), String> {
        run_validation(Some(&lookup))
    }

    #[test]
    fn unset_returns_default() {
        assert_eq!(
            parse_var(
                "VICTORY_TEST_SWITCH",
                Err(VarError::NotPresent),
                12u32,
                str::parse
            ),
            Ok(12)
        );
    }

    #[test]
    fn trimmed_valid_value_parses() {
        assert_eq!(
            parse_var(
                "VICTORY_TEST_SWITCH",
                Ok("  42 \n".into()),
                12u32,
                str::parse
            ),
            Ok(42)
        );
    }

    #[test]
    fn invalid_value_returns_error() {
        let err = parse_var(
            "VICTORY_TEST_SWITCH",
            Ok("not-a-number".into()),
            12u32,
            str::parse,
        )
        .unwrap_err();
        assert!(err.contains("VICTORY_TEST_SWITCH"), "{err}");
        assert!(err.contains("not-a-number"), "{err}");
    }

    #[test]
    fn empty_value_returns_error() {
        let err =
            parse_var("VICTORY_TEST_SWITCH", Ok("   ".into()), 12u32, str::parse).unwrap_err();
        assert!(err.contains("VICTORY_TEST_SWITCH"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn non_utf8_value_returns_error() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let bad = OsString::from_wide(&[0xD800]);
        let err = parse_var(
            "VICTORY_TEST_SWITCH",
            Err(VarError::NotUnicode(bad)),
            12u32,
            str::parse,
        )
        .unwrap_err();
        assert!(err.contains("VICTORY_TEST_SWITCH"), "{err}");
        assert!(err.contains("UTF-8"), "{err}");
    }

    #[test]
    fn validate_switches_accepts_unset_environment() {
        assert_eq!(
            validate_switches_with(|_| Err(VarError::NotPresent)),
            Ok(())
        );
    }

    #[test]
    fn validate_switches_rejects_every_parsed_switch() {
        let mut cases = vec![
            ("VICTORY_DSP_GAIN", "-1.0"),
            ("VICTORY_HOST_PADS", "0"),
            ("VICTORY_IMAGE_WATCH", "odd=3:3"),
        ];
        #[cfg(windows)]
        cases.extend([
            ("VICTORY_VIEW_THREADS", "17"),
            ("VICTORY_DSTORAGE_IO", "directt"),
            ("VICTORY_WALLS_TRACE", "3"),
            ("VICTORY_DSTORAGE_TRACE", "9"),
            ("VICTORY_DSTORAGE_RETRIES", "many"),
            ("VICTORY_MAP_THREADS", "0"),
            ("VICTORY_PROCESS_PRIORITY", "high"),
            ("VICTORY_UMEM_SO", "   "),
        ]);
        #[cfg(all(windows, feature = "diagnostics"))]
        cases.push(("VICTORY_KEYS", "abc:Enter"));

        for (name, bad) in cases {
            let err = validate_switches_with(|asked| {
                if asked == name {
                    Ok(bad.into())
                } else {
                    Err(VarError::NotPresent)
                }
            })
            .unwrap_err();
            assert!(err.contains(name), "expected {name} in error: {err}");
        }
    }

    #[test]
    fn validate_switches_reports_multiple_errors() {
        let err = validate_switches_with(|asked| match asked {
            "VICTORY_DSP_GAIN" => Ok("0".into()),
            "VICTORY_HOST_PADS" => Ok("false".into()),
            _ => Err(VarError::NotPresent),
        })
        .unwrap_err();
        assert!(err.contains("VICTORY_DSP_GAIN"), "{err}");
        assert!(err.contains("VICTORY_HOST_PADS"), "{err}");
    }

    #[test]
    fn validate_switches_succeeds_on_clean_env() {
        assert_eq!(validate_switches(), Ok(()));
    }
}
