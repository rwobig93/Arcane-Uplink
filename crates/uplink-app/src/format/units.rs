//! Metric unit scaling and binary byte sizes. Sizes use binary maths and binary names
//! (KiB, MiB, GiB, TiB) throughout.

use super::rate::{scale_network_rate_series, ScaledSeries};
use super::UNKNOWN;
use crate::config::NetworkRateUnit;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, PartialEq)]
pub struct ScaledMetricUnit {
    pub values: Vec<f64>,
    pub unit: Option<String>,
}

/// Scales one history series for display: `bytes` to MiB and `bytes/s` to MiB/s; every other
/// unit, including none, passes through unchanged. A pure conversion - a tiny reading is never
/// raised to a floor. `network_rate` is `Some` for the network rx/tx series, which follow the
/// network rate preference instead; disk throughput shares the `bytes/s` unit but passes `None`.
pub fn scale_metric_unit(
    unit: Option<&str>,
    values: &[f64],
    network_rate: Option<NetworkRateUnit>,
) -> ScaledMetricUnit {
    if let Some(preference) = network_rate {
        let ScaledSeries { values, unit } = scale_network_rate_series(preference, values);
        return ScaledMetricUnit {
            values,
            unit: Some(unit.into()),
        };
    }
    let label = match unit {
        Some("bytes") => Some("MiB"),
        Some("bytes/s") => Some("MiB/s"),
        _ => None,
    };
    match label {
        Some(label) => ScaledMetricUnit {
            values: values.iter().map(|v| v / BYTES_PER_MIB).collect(),
            unit: Some(label.into()),
        },
        None => ScaledMetricUnit {
            values: values.to_vec(),
            unit: unit.map(str::to_owned),
        },
    }
}

/// Panel title with the (already scaled) unit in parentheses when present.
pub fn metric_panel_title(title: &str, unit: Option<&str>) -> String {
    match unit {
        Some(unit) if !unit.is_empty() => format!("{title} ({unit})"),
        _ => title.to_owned(),
    }
}

/// Legend text for a history value. An exact zero is a bare `0`; magnitudes of at least 0.01
/// use two decimals (whole numbers stay bare); anything smaller non-zero uses two significant
/// figures so a tiny real reading never reads as idle.
pub fn format_resource_history_value(value: f64) -> String {
    if value == 0.0 {
        return "0".into();
    }
    if value.abs() < 0.01 {
        return to_precision_2(value);
    }
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// Two significant figures: fixed notation down to 1e-6, exponential below.
fn to_precision_2(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let exponent = value.abs().log10().floor() as i32;
    if exponent < -6 {
        format!("{value:.1e}")
    } else {
        let decimals = usize::try_from(1 - exponent).unwrap_or(0);
        format!("{value:.decimals$}")
    }
}

fn format_bytes(value: u64) -> String {
    if value < 1024 {
        return format!("{value} B");
    }
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    let mut n = value as f64 / 1024.0;
    let mut index = 0;
    while n >= 1024.0 && index < UNITS.len() - 1 {
        n /= 1024.0;
        index += 1;
    }
    format!("{n:.1} {}", UNITS[index])
}

/// `None` is unknown, never `0`.
pub fn format_size(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| UNKNOWN.into(), format_bytes)
}

/// [`format_size`] with a leading `~` when the source's size is approximate.
pub fn format_size_approximate(bytes: Option<u64>, approximate: bool) -> String {
    match bytes {
        None => UNKNOWN.into(),
        Some(value) if approximate => format!("~{}", format_bytes(value)),
        Some(value) => format_bytes(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: f64 = 1024.0 * 1024.0;

    fn scale(unit: &str, values: &[f64]) -> ScaledMetricUnit {
        scale_metric_unit(Some(unit), values, None)
    }

    mod scale_metric_unit {
        use super::*;

        #[test]
        fn scales_bytes_to_mib_using_binary_maths() {
            let r = scale("bytes", &[MIB, 2.0 * MIB]);
            assert_eq!(r.unit.as_deref(), Some("MiB"));
            assert_eq!(r.values, vec![1.0, 2.0]);
        }

        #[test]
        fn scales_bytes_per_s_to_mib_per_s_using_binary_maths() {
            let r = scale("bytes/s", &[512.0 * 1024.0]);
            assert_eq!(r.unit.as_deref(), Some("MiB/s"));
            assert_eq!(r.values, vec![0.5]);
        }

        #[test]
        fn passes_other_units_through_unchanged() {
            for (unit, value) in [
                ("%", 55.4),
                ("mhz", 3400.0),
                ("celsius", 62.1),
                ("load", 1.25),
            ] {
                let r = scale(unit, &[value]);
                assert_eq!(r.unit.as_deref(), Some(unit));
                assert_eq!(r.values, vec![value]);
            }
        }

        #[test]
        fn passes_an_undefined_unit_through_unchanged() {
            let r = scale_metric_unit(None, &[42.0], None);
            assert_eq!(r.unit, None);
            assert_eq!(r.values, vec![42.0]);
        }

        #[test]
        fn leaves_an_exact_zero_byte_reading_at_zero() {
            assert_eq!(scale("bytes", &[0.0]).values, vec![0.0]);
        }

        #[test]
        fn converts_a_very_small_byte_reading_to_its_true_fractional_mib_value() {
            let r = scale("bytes", &[500.0]);
            assert!((r.values[0] - 500.0 / MIB).abs() < 1e-12);
            assert_ne!(r.values[0], 0.01);
        }

        #[test]
        fn converts_a_very_small_bytes_per_s_reading_to_its_true_fractional_mib_per_s_value() {
            let r = scale("bytes/s", &[10.0]);
            assert!((r.values[0] - 10.0 / MIB).abs() < 1e-12);
            assert_ne!(r.values[0], 0.01);
        }

        #[test]
        fn converts_a_byte_reading_above_the_old_clamp_floor_at_its_true_magnitude() {
            let r = scale("bytes", &[0.02 * MIB]);
            assert!((r.values[0] - 0.02).abs() < 1e-9);
        }

        #[test]
        fn scales_network_rate_metrics_to_mbps_when_the_preference_is_bits() {
            let r = scale_metric_unit(
                Some("bytes/s"),
                &[125_000.0, 250_000.0],
                Some(NetworkRateUnit::Bits),
            );
            assert_eq!(r.unit.as_deref(), Some("Mbps"));
            assert_eq!(r.values, vec![1.0, 2.0]);
        }

        #[test]
        fn scales_network_rate_metrics_to_mib_per_s_when_the_preference_is_bytes() {
            let r = scale_metric_unit(Some("bytes/s"), &[MIB], Some(NetworkRateUnit::Bytes));
            assert_eq!(r.unit.as_deref(), Some("MiB/s"));
            assert!((r.values[0] - 1.0).abs() < 1e-12);
        }

        #[test]
        fn leaves_disk_throughput_on_mib_per_s_even_though_it_shares_the_unit() {
            let r = scale_metric_unit(Some("bytes/s"), &[512.0 * 1024.0], None);
            assert_eq!(r.unit.as_deref(), Some("MiB/s"));
            assert!((r.values[0] - 0.5).abs() < 1e-12);
        }
    }

    mod format_resource_history_value {
        use super::*;

        #[test]
        fn renders_an_exact_zero_as_an_unambiguous_bare_zero() {
            assert_eq!(format_resource_history_value(0.0), "0");
        }

        #[test]
        fn renders_a_tiny_non_zero_value_distinct_from_zero() {
            let formatted = format_resource_history_value(500.0 / MIB);
            assert_eq!(formatted, "0.00048");
            assert_ne!(formatted, "0.00");
            assert_ne!(formatted, "0");
        }

        #[test]
        fn renders_an_extremely_tiny_value_in_exponential_form() {
            assert_eq!(format_resource_history_value(1.0 / MIB), "9.5e-7");
        }

        #[test]
        fn renders_values_just_below_the_threshold_in_fixed_notation() {
            assert_eq!(format_resource_history_value(0.005), "0.0050");
        }

        #[test]
        fn keeps_the_compact_two_decimal_style_at_or_above_the_threshold() {
            assert_eq!(format_resource_history_value(128.4), "128.40");
            assert_eq!(format_resource_history_value(0.01), "0.01");
        }

        #[test]
        fn keeps_whole_numbers_bare() {
            assert_eq!(format_resource_history_value(128.0), "128");
        }
    }

    mod metric_panel_title {
        use super::*;

        #[test]
        fn carries_the_scaled_unit_into_the_panel_title() {
            let unit = scale("bytes", &[]).unit;
            assert_eq!(
                metric_panel_title("Memory used", unit.as_deref()),
                "Memory used (MiB)"
            );
        }

        #[test]
        fn carries_the_scaled_bytes_per_s_unit_into_the_panel_title() {
            let unit = scale("bytes/s", &[]).unit;
            assert_eq!(
                metric_panel_title("Disk read", unit.as_deref()),
                "Disk read (MiB/s)"
            );
        }

        #[test]
        fn omits_the_parenthetical_when_there_is_no_unit() {
            assert_eq!(metric_panel_title("CPU total", None), "CPU total");
        }

        #[test]
        fn leaves_a_pass_through_units_title_unchanged() {
            let unit = scale("%", &[]).unit;
            assert_eq!(
                metric_panel_title("CPU pressure", unit.as_deref()),
                "CPU pressure (%)"
            );
        }
    }

    mod format_size {
        use super::*;

        #[test]
        fn renders_unknown_for_a_none_size_never_zero() {
            assert_eq!(format_size(None), "unknown");
        }

        #[test]
        fn formats_bytes_under_1024_as_b() {
            assert_eq!(format_size(Some(512)), "512 B");
        }

        #[test]
        fn formats_larger_sizes_with_a_scaled_binary_unit() {
            assert_eq!(format_size(Some(2 * 1024 * 1024)), "2.0 MiB");
        }

        #[test]
        fn caps_at_tib() {
            assert_eq!(format_size(Some(2048 * 1024_u64.pow(3))), "2.0 TiB");
        }
    }

    mod format_size_approximate {
        use super::*;

        #[test]
        fn renders_unknown_for_a_none_size_regardless_of_source() {
            assert_eq!(format_size_approximate(None, true), "unknown");
        }

        #[test]
        fn prefixes_a_tilde_for_an_approximate_size() {
            assert_eq!(format_size_approximate(Some(1024), true), "~1.0 KiB");
        }

        #[test]
        fn does_not_prefix_a_tilde_for_a_precise_size() {
            assert_eq!(format_size_approximate(Some(1024), false), "1.0 KiB");
        }
    }
}
