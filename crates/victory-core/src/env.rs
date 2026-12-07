//! Common parsing for startup environment switches.

use std::env::VarError;
use std::fmt::Display;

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
