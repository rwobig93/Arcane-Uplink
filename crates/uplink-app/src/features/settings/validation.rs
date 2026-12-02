//! Pure validation for the Settings form fields. `Err` carries the message shown next to the
//! field. The agent refuses invalid values with `BadRequest` and never clamps, so these checks
//! only spare a round trip.

use uplink_proto::resources::{MAX_LINK_SPEED_OVERRIDE_BPS, MIN_SAMPLE_INTERVAL_MS};

/// The agent has no upper bound on the sampling interval; a minute keeps the history useful.
pub const MAX_SAMPLE_INTERVAL_MS: u32 = 60_000;

/// Privileged ports are refused because the agent runs privileged and could bind one. Port 0
/// would let the OS choose, leaving no stable port to point a client at.
pub const MIN_LOCAL_API_PORT: u32 = 1024;
pub const MAX_LOCAL_API_PORT: u32 = 65535;

pub const BPS_PER_MBPS: f64 = 1_000_000.0;

/// Parses numeric field text. Empty or unparsable text is `NaN`, which every validator rejects.
pub fn parse_number(text: &str) -> f64 {
    text.trim().parse::<f64>().unwrap_or(f64::NAN)
}

fn whole(value: f64, what: &str) -> Result<(), String> {
    if value.is_finite() && value.fract() == 0.0 {
        Ok(())
    } else {
        Err(what.to_owned())
    }
}

/// A whole number within `range`, named by `name` in the message.
pub fn validate_whole_in(
    value: f64,
    name: &str,
    range: std::ops::RangeInclusive<u32>,
) -> Result<u32, String> {
    let message = || {
        format!(
            "{name} must be a whole number from {} to {}.",
            range.start(),
            range.end()
        )
    };
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 {
        return Err(message());
    }
    let value = value as u64;
    match u32::try_from(value) {
        Ok(v) if range.contains(&v) => Ok(v),
        _ => Err(message()),
    }
}

/// A sampling interval typed in seconds, returned in milliseconds.
pub fn validate_sampling_seconds(text: &str) -> Result<u32, String> {
    let min = MIN_SAMPLE_INTERVAL_MS;
    let seconds = parse_number(text);
    let ms = (seconds * 1000.0).round();
    if !seconds.is_finite() || ms < f64::from(min) || ms > f64::from(MAX_SAMPLE_INTERVAL_MS) {
        return Err(format!(
            "Reading interval must be a number of seconds from {} to {}.",
            seconds_text(min),
            seconds_text(MAX_SAMPLE_INTERVAL_MS)
        ));
    }
    Ok(ms as u32)
}

/// `250` -> `0.25`, `1000` -> `1`.
pub fn seconds_text(ms: u32) -> String {
    format_mbps_number(f64::from(ms) / 1000.0)
}

pub fn validate_local_api_port(value: f64) -> Result<u16, String> {
    whole(value, "Port must be a whole number.")?;
    if value < f64::from(MIN_LOCAL_API_PORT) || value > f64::from(MAX_LOCAL_API_PORT) {
        return Err(format!(
            "Port must be between {MIN_LOCAL_API_PORT} and {MAX_LOCAL_API_PORT}."
        ));
    }
    Ok(value as u16)
}

/// A link speed override typed in Mbps, returned in bits per second.
pub fn validate_override_mbps(text: &str) -> Result<u64, String> {
    if text.trim().is_empty() {
        return Err("Enter a speed in Mbps.".into());
    }
    let mbps = parse_number(text);
    if !mbps.is_finite() || mbps <= 0.0 {
        return Err("Must be a positive number of Mbps.".into());
    }
    let bps = (mbps * BPS_PER_MBPS).round();
    if bps < 1.0 {
        return Err("Must be at least 1 bit per second.".into());
    }
    if bps > MAX_LINK_SPEED_OVERRIDE_BPS as f64 {
        return Err(format!(
            "Must be at most {} Mbps.",
            MAX_LINK_SPEED_OVERRIDE_BPS / 1_000_000
        ));
    }
    Ok(bps as u64)
}

/// Mbps text for a stored override, without a trailing `.0`.
pub fn bps_to_mbps_text(bps: u64) -> String {
    format_mbps_number(bps as f64 / BPS_PER_MBPS)
}

/// `1000` -> `1000`, `2.5` -> `2.5`, at most three fraction digits.
pub fn format_mbps_number(mbps: f64) -> String {
    let text = format!("{mbps:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_windows_are_range_checked() {
        assert_eq!(validate_whole_in(7.0, "Window", 7..=365), Ok(7));
        for bad in [6.0, 366.0, 1.5, -1.0, f64::INFINITY, 5_000_000_000.0] {
            let error = validate_whole_in(bad, "Event log", 7..=365).unwrap_err();
            assert_eq!(error, "Event log must be a whole number from 7 to 365.");
        }
    }

    #[test]
    fn sampling_seconds_convert_to_milliseconds() {
        assert_eq!(validate_sampling_seconds("1"), Ok(1000));
        assert_eq!(validate_sampling_seconds(" 0.25 "), Ok(250));
        assert_eq!(validate_sampling_seconds("60"), Ok(60_000));
        for bad in ["0.2", "61", "abc", ""] {
            assert!(validate_sampling_seconds(bad).is_err(), "{bad}");
        }
        assert_eq!(seconds_text(250), "0.25");
        assert_eq!(seconds_text(1000), "1");
    }

    #[test]
    fn port_accepts_unprivileged_ports() {
        assert_eq!(validate_local_api_port(9713.0), Ok(9713));
        assert_eq!(validate_local_api_port(1024.0), Ok(1024));
        assert_eq!(validate_local_api_port(65535.0), Ok(65535));
    }

    #[test]
    fn port_rejects_privileged_zero_and_out_of_range() {
        for port in [80.0, 1023.0, 0.0, 65536.0, -1.0] {
            assert!(validate_local_api_port(port).is_err(), "{port}");
        }
    }

    #[test]
    fn port_rejects_non_integers_and_non_finite_values() {
        for port in [9713.5, f64::NAN, f64::INFINITY] {
            assert!(validate_local_api_port(port).is_err());
        }
    }

    #[test]
    fn unparsable_text_is_rejected_by_every_validator() {
        let nan = parse_number("abc");
        assert!(validate_whole_in(nan, "Window", 1..=10).is_err());
        assert!(validate_local_api_port(parse_number("")).is_err());
        assert_eq!(parse_number(" 42 "), 42.0);
    }

    #[test]
    fn override_converts_mbps_to_bps() {
        assert_eq!(validate_override_mbps("1000"), Ok(1_000_000_000));
        assert_eq!(validate_override_mbps(" 2.5 "), Ok(2_500_000));
    }

    #[test]
    fn override_rejects_blank_non_positive_and_oversized() {
        assert_eq!(
            validate_override_mbps("  "),
            Err("Enter a speed in Mbps.".into())
        );
        for text in ["0", "-5", "abc", "NaN"] {
            assert_eq!(
                validate_override_mbps(text),
                Err("Must be a positive number of Mbps.".into()),
                "{text}"
            );
        }
        assert!(validate_override_mbps("0.0000001").is_err());
        assert!(validate_override_mbps("1000000000001").is_err());
    }

    #[test]
    fn mbps_text_drops_trailing_zeros() {
        assert_eq!(bps_to_mbps_text(1_000_000_000), "1000");
        assert_eq!(bps_to_mbps_text(2_500_000), "2.5");
        assert_eq!(format_mbps_number(0.0), "0");
    }
}
