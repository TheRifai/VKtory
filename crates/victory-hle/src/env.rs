//! Environment-switch parsing and startup validation for `victory-hle`
//! (AGENTS.md rule 2): an unset variable uses its default; a set value that
//! does not parse stops the start instead of silently falling back to the
//! default.

use std::env::VarError;
pub(crate) use victory_core::env::Switch;
use victory_core::env::SwitchCheck;
use victory_core::env::validate_switches as validate_switch_list;

// Common switch parsing and validation are implemented in victory-core; this
// module collects victory-hle's switches for startup validation.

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
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut switches: Vec<&dyn SwitchCheck> = vec![
        &crate::modules::dsp::GAIN_SWITCH,
        &crate::modules::gameinput::HOST_PADS,
        &crate::image_watch::WATCH,
    ];
    #[cfg(windows)]
    {
        switches.push(&crate::modules::dstorage::IO);
        switches.push(&crate::modules::dstorage::WALLS_TRACE);
        switches.push(&crate::modules::dstorage::TRACE);
        switches.push(&crate::modules::dstorage::RETRIES);
        switches.push(&crate::modules::xmem::MAP_THREADS);
        switches.push(&crate::runtime::PROCESS_PRIORITY);
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    switches.push(&crate::modules::gameinput::script::KEYS);

    let own = validate_switch_list(&switches, lookup);
    let gpu = victory_gpu::validate_switches(lookup);
    #[cfg(windows)]
    let loader = victory_loader::validate_switches(lookup);
    #[cfg(not(windows))]
    let loader: Result<(), String> = Ok(());
    #[cfg(windows)]
    let umem = match lookup {
        Some(f) => crate::modules::umem::SO_PATH.check_with(f).map(|_| ()),
        None => crate::modules::umem::SO_PATH.read_env().map(|_| ()),
    };
    #[cfg(not(windows))]
    let umem: Result<(), String> = Ok(());
    let errors: Vec<_> = [own, gpu, loader, umem].into_iter().filter_map(Result::err).collect();
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// Validates and caches every parsed `victory-hle` and `victory-gpu` environment
/// switch, plus the UMEM library path, before loading the title or starting
/// worker threads (AGENTS.md rule 2).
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
            ("VICTORY_FRAME_RATE", "30"),
            ("VICTORY_CLOCK_LOG", "yes"),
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

    #[cfg(windows)]
    #[test]
    fn startup_reports_all_three_invalid_gpu_switches() {
        let cases = [
            ("VICTORY_FAST_CORES", "-1"),
            ("VICTORY_SHADER_KEY", "sources"),
            ("VICTORY_VKBACK_DEDUPE", "true"),
        ];
        let result = validate_switches_with(|name| {
            cases.iter().find(|(key, _)| *key == name).map_or(
                Err(VarError::NotPresent),
                |(_, value)| Ok((*value).into()),
            )
        });
        assert!(result.is_err(), "startup accepted all three invalid settings");
        let err = result.unwrap_err();
        for (name, value) in cases {
            assert!(err.lines().any(|line| line.contains(name) && line.contains(value)), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn startup_reports_invalid_guard_rest_and_display_mode() {
        let cases = [
            ("VICTORY_GUARD_REST", "1"),
            ("VICTORY_DISPLAY_MODE", "7681x2160"),
        ];
        let result = validate_switches_with(|name| {
            cases.iter().find(|(key, _)| *key == name).map_or(
                Err(VarError::NotPresent),
                |(_, value)| Ok((*value).into()),
            )
        });
        assert!(result.is_err(), "startup accepted both invalid settings");
        let err = result.unwrap_err();
        for (name, value) in cases {
            assert!(
                err.lines().any(|line| line.contains(name) && line.contains(&format!("{value:?}"))),
                "{err}"
            );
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
