//! CPU-side temperature from the firmware's ACPI thermal zones, read through
//! the `\Thermal Zone Information(*)\Temperature` PDH counter (Kelvin, no
//! elevation, no driver). Zones describe chassis or board temperatures rather
//! than die temperature, and many desktop firmwares report a null or fixed
//! value, so a zone is only reported once its series is in range and has
//! actually varied.

use std::collections::{HashMap, VecDeque};

use uplink_proto::resources::TemperatureReading;
use windows::Win32::System::Performance::PDH_HCOUNTER;

use super::pdh::{sync_wildcard_counters, PdhQuery};
use crate::error::SourceError;

pub const THERMAL_ZONE_PATH: &str = r"\Thermal Zone Information(*)\Temperature";

/// Label of every reading this source emits (suffixed when a machine exposes
/// several zones, so each keeps its own series).
pub const THERMAL_ZONE_LABEL: &str = "Thermal zone (board)";

/// Capability reason when no zone yields a plausible reading.
pub const NO_USABLE_ZONE_REASON: &str = "No usable thermal zone reported by this PC's firmware";

const MIN_PLAUSIBLE_C: f64 = 0.0;
const MAX_PLAUSIBLE_C: f64 = 120.0;
/// Samples a zone must have shown before it can be judged non-constant.
const MIN_SAMPLES: usize = 4;
const HISTORY_LEN: usize = 12;

const KELVIN_OFFSET: f64 = 273.15;

/// PDH reports whole Kelvin.
pub fn kelvin_to_celsius(kelvin: f64) -> f64 {
    kelvin - KELVIN_OFFSET
}

/// `MSAcpi_ThermalZoneTemperature.CurrentTemperature` is tenths of Kelvin.
pub fn deci_kelvin_to_celsius(deci_kelvin: f64) -> f64 {
    kelvin_to_celsius(deci_kelvin / 10.0)
}

/// Whether a zone's recent readings (oldest first) are worth showing: the
/// latest is finite and within range, enough samples exist, and the series
/// is not constant.
pub fn is_plausible(history: &[f64]) -> bool {
    let Some(&latest) = history.last() else {
        return false;
    };
    if history.len() < MIN_SAMPLES
        || !latest.is_finite()
        || !(MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C).contains(&latest)
    {
        return false;
    }
    history.iter().any(|v| (v - latest).abs() > f64::EPSILON)
}

/// Series label for `instance`; the bare label when the machine exposes a
/// single zone.
pub fn zone_label(instance: &str, zone_count: usize) -> String {
    if zone_count <= 1 {
        THERMAL_ZONE_LABEL.to_string()
    } else {
        format!("{THERMAL_ZONE_LABEL} {instance}")
    }
}

/// Capability reason for a source that does (`None`) or does not produce a
/// plausible reading.
pub fn unavailable_reason(available: bool) -> Option<String> {
    (!available).then(|| NO_USABLE_ZONE_REASON.to_string())
}

pub struct ThermalZoneSource {
    query: PdhQuery,
    counters: HashMap<String, PDH_HCOUNTER>,
    history: HashMap<String, VecDeque<f64>>,
    available: bool,
}

// Same ownership reasoning as `PdhQuery`: only the sampler thread touches it.
unsafe impl Send for ThermalZoneSource {}

impl ThermalZoneSource {
    pub fn open() -> Result<Self, SourceError> {
        Ok(Self {
            query: PdhQuery::open()?,
            counters: HashMap::new(),
            history: HashMap::new(),
            available: false,
        })
    }

    /// True when the last [`Self::sample`] produced at least one reading.
    pub fn temperatures_available(&self) -> bool {
        self.available
    }

    /// Plausible zone readings for this tick; empty when the firmware
    /// exposes no zones or none passes [`is_plausible`]. Never an error.
    pub fn sample(&mut self) -> Vec<TemperatureReading> {
        let readings = self.read().unwrap_or_else(|err| {
            tracing::debug!(error = %err, "thermal zone PDH sample failed");
            Vec::new()
        });
        self.available = !readings.is_empty();
        readings
    }

    fn read(&mut self) -> Result<Vec<TemperatureReading>, SourceError> {
        sync_wildcard_counters(&mut self.query, &mut self.counters, THERMAL_ZONE_PATH)?;
        self.history
            .retain(|instance, _| self.counters.contains_key(instance));
        self.query.collect()?;

        let zone_count = self.counters.len();
        let mut instances: Vec<&String> = self.counters.keys().collect();
        instances.sort();
        let mut readings = Vec::new();
        for instance in instances {
            let Some(kelvin) = PdhQuery::formatted_value(self.counters[instance])? else {
                continue;
            };
            let celsius = kelvin_to_celsius(kelvin);
            let history = self.history.entry(instance.clone()).or_default();
            if history.len() == HISTORY_LEN {
                history.pop_front();
            }
            history.push_back(celsius);
            if is_plausible(history.make_contiguous()) {
                readings.push(TemperatureReading {
                    label: zone_label(instance, zone_count),
                    celsius,
                });
            }
        }
        Ok(readings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kelvin_and_deci_kelvin_convert_to_celsius() {
        assert!((kelvin_to_celsius(300.0) - 26.85).abs() < 1e-9);
        assert!((deci_kelvin_to_celsius(3_000.0) - 26.85).abs() < 1e-9);
        assert!((deci_kelvin_to_celsius(3_232.0) - 50.05).abs() < 1e-9);
    }

    #[test]
    fn a_constant_series_is_rejected() {
        assert!(!is_plausible(&[27.8; 8]));
    }

    #[test]
    fn a_series_with_too_few_samples_is_not_yet_plausible() {
        assert!(!is_plausible(&[]));
        assert!(!is_plausible(&[40.0, 41.0, 42.0]));
    }

    #[test]
    fn a_varying_in_range_series_is_accepted() {
        assert!(is_plausible(&[40.0, 41.0, 40.0, 42.0]));
    }

    #[test]
    fn out_of_range_or_non_finite_latest_values_are_rejected() {
        assert!(!is_plausible(&[40.0, 41.0, 42.0, 121.0]));
        assert!(!is_plausible(&[40.0, 41.0, 42.0, -1.0]));
        assert!(!is_plausible(&[40.0, 41.0, 42.0, f64::NAN]));
        assert!(is_plausible(&[40.0, 41.0, 42.0, 120.0]));
    }

    #[test]
    fn a_single_zone_uses_the_bare_label_and_several_are_distinguished() {
        assert_eq!(zone_label(r"\_sb.tz00", 1), "Thermal zone (board)");
        assert_eq!(
            zone_label(r"\_sb.tz01", 2),
            r"Thermal zone (board) \_sb.tz01"
        );
    }

    #[test]
    fn capability_reason_is_absent_when_available_and_has_no_install_hint_otherwise() {
        assert_eq!(unavailable_reason(true), None);
        assert_eq!(
            unavailable_reason(false).as_deref(),
            Some("No usable thermal zone reported by this PC's firmware")
        );
    }
}
