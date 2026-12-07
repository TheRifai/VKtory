//! Common parsing for startup environment switches.

use std::env::VarError;
use std::fmt::Display;
use std::sync::OnceLock;

/// Parses an already-read `std::env::var` result. An unset variable uses
/// `default`. Non-Unicode or invalid input returns an error naming the switch
/// and its original value. The parser receives the trimmed value.
pub fn parse_var<T, E: Display>(
    name: &str,
    raw: Result<String, VarError>,
    default: T,
    parse: impl FnOnce(&str) -> Result<T, E>,
) -> Result<T, String> {
    match raw {
        Err(VarError::NotPresent) => Ok(default),
        Err(VarError::NotUnicode(value)) => Err(format!("{name}: invalid UTF-8 value {value:?}")),
        Ok(value) => {
            parse(value.trim()).map_err(|err| format!("{name}: invalid value {value:?}: {err}"))
        }
    }
}

/// A parsed environment switch with one cached value.
///
/// Startup validation initializes every switch before worker threads or
/// title code start. `parse_raw` and `check_with` let tests validate injected
/// environment values without changing the cache.
pub struct Switch<T: 'static> {
    name: &'static str,
    default: fn() -> T,
    parse: fn(&str) -> Result<T, String>,
    slot: OnceLock<T>,
}

impl<T: 'static> Switch<T> {
    pub const fn new(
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

    pub fn parse_raw(&self, raw: Result<String, VarError>) -> Result<T, String> {
        parse_var(self.name, raw, (self.default)(), self.parse)
    }

    /// Reads and parses from the process environment without caching.
    pub fn read_env(&self) -> Result<T, String> {
        self.parse_raw(std::env::var(self.name))
    }

    /// Reads from the process environment and caches the parsed value.
    pub fn init(&self) -> Result<&T, String> {
        if let Some(value) = self.slot.get() {
            return Ok(value);
        }
        let parsed = self.read_env()?;
        Ok(self.slot.get_or_init(|| parsed))
    }

    /// Returns the cached value, initializing it if necessary.
    pub fn get(&self) -> &T {
        self.init()
            .unwrap_or_else(|err| panic!("environment switch was not validated: {err}"))
    }

    /// Validates this switch from `lookup` without mutating its cached slot.
    pub fn check_with(
        &self,
        lookup: &dyn Fn(&str) -> Result<String, VarError>,
    ) -> Result<T, String> {
        self.parse_raw(lookup(self.name))
    }
}

/// One switch that can participate in the common startup validation loop.
pub trait SwitchCheck {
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

/// Validates each switch and joins all errors, rather than stopping at the
/// first invalid setting. An injected lookup leaves all cached values alone.
pub fn validate_switches(
    switches: &[&dyn SwitchCheck],
    lookup: Option<&dyn Fn(&str) -> Result<String, VarError>>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for switch in switches {
        let result = match lookup {
            Some(lookup) => switch.lookup_check(lookup),
            None => switch.init_check(),
        };
        if let Err(err) = result {
            errors.push(err);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_returns_default() {
        assert_eq!(
            parse_var("TEST", Err(VarError::NotPresent), 12u32, str::parse),
            Ok(12)
        );
    }

    #[test]
    fn trimmed_valid_value_parses() {
        assert_eq!(
            parse_var("TEST", Ok("  42 \n".into()), 12u32, str::parse),
            Ok(42)
        );
    }

    #[test]
    fn invalid_value_returns_error() {
        let err = parse_var("TEST", Ok("not-a-number".into()), 12u32, str::parse).unwrap_err();
        assert!(err.contains("TEST"), "{err}");
        assert!(err.contains("not-a-number"), "{err}");
    }

    #[test]
    fn empty_value_returns_error() {
        let err = parse_var("TEST", Ok("   ".into()), 12u32, str::parse).unwrap_err();
        assert!(err.contains("TEST"), "{err}");
    }

    #[cfg(windows)]
    #[test]
    fn non_utf8_value_returns_error() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let bad = OsString::from_wide(&[0xD800]);
        let err = parse_var("TEST", Err(VarError::NotUnicode(bad)), 12u32, str::parse).unwrap_err();
        assert!(err.contains("TEST"), "{err}");
        assert!(err.contains("UTF-8"), "{err}");
    }

    fn default_count() -> usize {
        6
    }
    fn parse_count(s: &str) -> Result<usize, String> {
        s.parse().map_err(|_| "expected an integer".to_owned())
    }

    #[test]
    fn shared_switch_validation_aggregates_errors_without_caching_lookups() {
        let one = Switch::new("TEST_ONE", default_count, parse_count);
        let two = Switch::new("TEST_TWO", default_count, parse_count);
        let checks: [&dyn SwitchCheck; 2] = [&one, &two];
        let err = validate_switches(
            &checks,
            Some(&|name| match name {
                "TEST_ONE" => Ok("bad".to_owned()),
                _ => Ok("also bad".to_owned()),
            }),
        )
        .unwrap_err();
        assert!(err.contains("TEST_ONE"), "{err}");
        assert!(err.contains("TEST_TWO"), "{err}");
        assert_eq!(one.check_with(&|_| Err(VarError::NotPresent)), Ok(6));
    }
}
