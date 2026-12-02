//! Pure validation for the Settings form fields. `Err` carries the message shown next to the
//! field. The agent refuses invalid values with `BadRequest` and never clamps, so these checks
//! only spare a round trip.

use uplink_proto::resources::MAX_LINK_SPEED_OVERRIDE_BPS;

pub const MIN_RETENTION_DAYS: u32 = 1;
pub const MAX_RETENTION_DAYS: u32 = 365;

pub const MIN_SAMPLING_INTERVAL_MS: u32 = 250;
pub const MAX_SAMPLING_INTERVAL_MS: u32 = 60_000;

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

pub fn validate_retention_days(value: f64) -> Result<(), String> {
    whole(value, "Retention must be a whole number of days.")?;
    if value < f64::from(MIN_RETENTION_DAYS) || value > f64::from(MAX_RETENTION_DAYS) {
        return Err(format!(
            "Retention must be between {MIN_RETENTION_DAYS} and {MAX_RETENTION_DAYS} days."
        ));
    }
    Ok(())
}

pub fn validate_sampling_interval_ms(value: f64) -> Result<(), String> {
    whole(
        value,
        "Sampling interval must be a whole number of milliseconds.",
    )?;
    if value < f64::from(MIN_SAMPLING_INTERVAL_MS) || value > f64::from(MAX_SAMPLING_INTERVAL_MS) {
        return Err(format!(
            "Sampling interval must be between {MIN_SAMPLING_INTERVAL_MS} and {MAX_SAMPLING_INTERVAL_MS} ms."
        ));
    }
    Ok(())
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
    fn retention_accepts_values_within_range() {
        for days in [30.0, 1.0, 365.0] {
            assert_eq!(validate_retention_days(days), Ok(()));
        }
    }

    #[test]
    fn retention_rejects_out_of_range_values() {
        for days in [0.0, 366.0, -5.0] {
            assert!(validate_retention_days(days).is_err());
        }
    }

    #[test]
    fn retention_rejects_non_integers_and_non_finite_values() {
        for days in [1.5, f64::NAN, f64::INFINITY] {
            assert!(validate_retention_days(days).is_err());
        }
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
    fn sampling_accepts_values_within_range() {
        for ms in [1000.0, 250.0, 60_000.0] {
            assert_eq!(validate_sampling_interval_ms(ms), Ok(()));
        }
    }

    #[test]
    fn sampling_rejects_out_of_range_and_fractions() {
        for ms in [100.0, 120_000.0, 500.5] {
            assert!(validate_sampling_interval_ms(ms).is_err());
        }
    }

    #[test]
    fn unparsable_text_is_rejected_by_every_validator() {
        let nan = parse_number("abc");
        assert!(validate_retention_days(nan).is_err());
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
