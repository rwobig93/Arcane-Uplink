//! SMART health via `smartctl --json=c -H <device>` (privileged only,
//! agent-side; never attempted from the unprivileged UI-process fallback -
//! see `PrivilegeMode`). Degrades silently (`SmartHealth::Unknown`) when
//! `smartctl` is missing, the caller lacks permission, or the device
//! doesn't report a standard SMART status - never a hard collector failure.

use std::path::Path;
use std::process::Command;

use uplink_proto::resources::SmartHealth;

use crate::error::SourceError;

/// Extracts `smart_status.passed` from smartctl's `--json` output without a
/// full JSON parser (this crate has none) - a small, deliberately narrow
/// text scan is enough for the one field callers need.
pub fn parse_smart_status(json: &str) -> SmartHealth {
    let Some(status_start) = json.find("\"smart_status\"") else {
        return SmartHealth::Unknown;
    };
    let Some(passed_rel) = json[status_start..].find("\"passed\"") else {
        return SmartHealth::Unknown;
    };
    let after = &json[status_start + passed_rel + "\"passed\"".len()..];
    let after = after.trim_start();
    let Some(value) = after.strip_prefix(':') else {
        return SmartHealth::Unknown;
    };
    let value = value.trim_start();
    if value.starts_with("true") {
        SmartHealth::Passed
    } else if value.starts_with("false") {
        SmartHealth::Failing
    } else {
        SmartHealth::Unknown
    }
}

/// Runs `smartctl --json=c -H <device>` and parses its SMART overall-health
/// verdict. Callers gate this on `PrivilegeMode::Privileged` and
/// `ResourceSettings::smart_enabled`; this function only reports `Err` for
/// spawn failure (missing binary, permission denied) - a parseable-but-
/// verdictless response is `Ok(SmartHealth::Unknown)`, not an error.
pub fn query_smart_health(device: &Path) -> Result<SmartHealth, SourceError> {
    let output = Command::new("smartctl")
        .arg("--json=c")
        .arg("-H")
        .arg(device)
        .output()
        .map_err(|err| SourceError::Unavailable(format!("smartctl: {err}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_smart_status(&stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_passed_status() {
        let fixture = include_str!("../../../tests/fixtures/resources/smartctl_passed.json");
        assert_eq!(parse_smart_status(fixture), SmartHealth::Passed);
    }

    #[test]
    fn parses_failing_status() {
        let fixture = include_str!("../../../tests/fixtures/resources/smartctl_failing.json");
        assert_eq!(parse_smart_status(fixture), SmartHealth::Failing);
    }

    #[test]
    fn unknown_when_field_missing() {
        assert_eq!(parse_smart_status("{}"), SmartHealth::Unknown);
    }
}
