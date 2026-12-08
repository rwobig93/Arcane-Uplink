//! CPU-side temperature from the firmware's ACPI thermal zones, read through
//! the `\Thermal Zone Information(*)` PDH counters (no elevation, no driver).
//! Zones describe chassis or board temperatures rather than die temperature,
//! and many desktop firmwares report a null or fixed value, so a zone is only
//! trusted once its series is in range and has actually varied; after that it
//! keeps reporting however long the value holds still.

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;

use uplink_proto::resources::{TemperatureKind, TemperatureReading};
use windows::Win32::System::Performance::PDH_HCOUNTER;

use super::pdh::{sync_wildcard_counters, PdhQuery};
use super::smbios::SmbiosTable;
use crate::error::SourceError;
use crate::resources::common::virt::VirtualMachine;

pub const THERMAL_ZONE_PATH: &str = r"\Thermal Zone Information(*)\Temperature";

/// Same zones at finer resolution; absent on some Windows builds.
pub const THERMAL_ZONE_HIGH_PRECISION_PATH: &str =
    r"\Thermal Zone Information(*)\High Precision Temperature";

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

/// Raw high-precision readings at or above this are tenths of a Kelvin: whole
/// Kelvin for any plausible zone stays below 400, tenths of a Kelvin starts
/// above 2700.
const DECI_KELVIN_MIN_RAW: f64 = 1000.0;

/// The `Temperature` counter reports whole Kelvin.
pub fn kelvin_to_celsius(kelvin: f64) -> f64 {
    kelvin - KELVIN_OFFSET
}

/// Tenths of a Kelvin, as ACPI `_TMP` reports.
pub fn deci_kelvin_to_celsius(deci_kelvin: f64) -> f64 {
    kelvin_to_celsius(deci_kelvin / 10.0)
}

/// Converts a `High Precision Temperature` reading. The counter's unit is
/// chosen from the magnitude so a build that reports whole Kelvin there does
/// not yield absurd values.
pub fn high_precision_to_celsius(raw: f64) -> f64 {
    if raw >= DECI_KELVIN_MIN_RAW {
        deci_kelvin_to_celsius(raw)
    } else {
        kelvin_to_celsius(raw)
    }
}

fn in_range(celsius: f64) -> bool {
    celsius.is_finite() && (MIN_PLAUSIBLE_C..=MAX_PLAUSIBLE_C).contains(&celsius)
}

/// Whether a zone's recent readings (oldest first) are worth showing: the
/// latest is finite and within range, enough samples exist, and the series
/// is not constant.
pub fn is_plausible(history: &[f64]) -> bool {
    let Some(&latest) = history.last() else {
        return false;
    };
    if history.len() < MIN_SAMPLES || !in_range(latest) {
        return false;
    }
    history.iter().any(|v| (v - latest).abs() > f64::EPSILON)
}

/// Whether a zone has yet proven itself a real sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneState {
    /// Not yet seen in range with a varying series; never reported.
    Pending,
    /// Has varied once; reported on every tick whose value is in range.
    Trusted,
}

/// Per-zone readings history and trust state.
#[derive(Debug)]
pub struct ZoneTracker {
    history: VecDeque<f64>,
    state: ZoneState,
}

impl ZoneTracker {
    pub fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(HISTORY_LEN),
            state: ZoneState::Pending,
        }
    }

    pub fn state(&self) -> ZoneState {
        self.state
    }

    pub fn history(&mut self) -> &[f64] {
        self.history.make_contiguous()
    }

    /// Records this tick's value and returns whether it should be reported.
    pub fn observe(&mut self, celsius: f64) -> bool {
        if self.history.len() == HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(celsius);
        if self.state == ZoneState::Pending && is_plausible(self.history.make_contiguous()) {
            self.state = ZoneState::Trusted;
        }
        self.state == ZoneState::Trusted && in_range(celsius)
    }
}

impl Default for ZoneTracker {
    fn default() -> Self {
        Self::new()
    }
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

/// The hypervisor this machine runs under, read from the SMBIOS system
/// identity once per process.
fn host_virtual_machine() -> Option<VirtualMachine> {
    static HOST: OnceLock<Option<VirtualMachine>> = OnceLock::new();
    *HOST.get_or_init(|| {
        let identity = SmbiosTable::read().ok()?.system_identity()?;
        VirtualMachine::detect(
            identity.manufacturer.as_deref().unwrap_or_default(),
            identity.product.as_deref().unwrap_or_default(),
        )
    })
}

/// Capability reason for a source that does (`None`) or does not produce a
/// plausible reading on this machine.
pub fn unavailable_reason(available: bool) -> Option<String> {
    unavailable_reason_on(available, host_virtual_machine())
}

/// [`unavailable_reason`] for a given machine: a virtual machine never gets
/// a sensor, so it is told apart from firmware that merely exposes no zone.
pub fn unavailable_reason_on(available: bool, vm: Option<VirtualMachine>) -> Option<String> {
    (!available).then(|| match vm {
        Some(vm) => vm.no_sensor_reason(),
        None => NO_USABLE_ZONE_REASON.to_string(),
    })
}

pub struct ThermalZoneSource {
    query: PdhQuery,
    counters: HashMap<String, PDH_HCOUNTER>,
    high_precision_counters: HashMap<String, PDH_HCOUNTER>,
    zones: HashMap<String, ZoneTracker>,
    available: bool,
}

// Same ownership reasoning as `PdhQuery`: only the sampler thread touches it.
unsafe impl Send for ThermalZoneSource {}

impl ThermalZoneSource {
    pub fn open() -> Result<Self, SourceError> {
        Ok(Self {
            query: PdhQuery::open()?,
            counters: HashMap::new(),
            high_precision_counters: HashMap::new(),
            zones: HashMap::new(),
            available: false,
        })
    }

    /// True when the last [`Self::sample`] produced at least one reading.
    pub fn temperatures_available(&self) -> bool {
        self.available
    }

    /// Trusted zone readings for this tick; empty when the firmware exposes
    /// no zones or none is trusted yet. Never an error.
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
        // The high-precision counter is optional; without it every zone falls
        // back to whole Kelvin.
        if sync_wildcard_counters(
            &mut self.query,
            &mut self.high_precision_counters,
            THERMAL_ZONE_HIGH_PRECISION_PATH,
        )
        .is_err()
        {
            self.high_precision_counters.clear();
        }
        self.zones
            .retain(|instance, _| self.counters.contains_key(instance));
        self.query.collect()?;

        let zone_count = self.counters.len();
        let mut instances: Vec<&String> = self.counters.keys().collect();
        instances.sort();
        let mut readings = Vec::new();
        for instance in instances {
            let high_precision = match self.high_precision_counters.get(instance) {
                Some(&counter) => PdhQuery::formatted_value(counter)?,
                None => None,
            };
            let celsius = match high_precision {
                Some(raw) => high_precision_to_celsius(raw),
                None => match PdhQuery::formatted_value(self.counters[instance])? {
                    Some(kelvin) => kelvin_to_celsius(kelvin),
                    None => continue,
                },
            };
            let zone = self.zones.entry(instance.clone()).or_default();
            let reportable = zone.observe(celsius);
            tracing::debug!(
                zone = %instance,
                state = ?zone.state(),
                history = ?zone.history(),
                "thermal zone sample"
            );
            if reportable {
                readings.push(TemperatureReading {
                    label: zone_label(instance, zone_count),
                    celsius,
                    kind: TemperatureKind::Board,
                });
            }
        }
        Ok(readings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VARYING: [f64; 4] = [40.0, 41.0, 40.0, 42.0];

    #[test]
    fn kelvin_and_deci_kelvin_convert_to_celsius() {
        assert!((kelvin_to_celsius(300.0) - 26.85).abs() < 1e-9);
        assert!((deci_kelvin_to_celsius(2982.0) - 25.05).abs() < 1e-9);
    }

    #[test]
    fn the_high_precision_unit_is_chosen_by_magnitude() {
        assert!((high_precision_to_celsius(2982.0) - 25.05).abs() < 1e-9);
        assert!((high_precision_to_celsius(298.0) - 24.85).abs() < 1e-9);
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
        assert!(is_plausible(&VARYING));
    }

    #[test]
    fn out_of_range_or_non_finite_latest_values_are_rejected() {
        assert!(!is_plausible(&[40.0, 41.0, 42.0, 121.0]));
        assert!(!is_plausible(&[40.0, 41.0, 42.0, -1.0]));
        assert!(!is_plausible(&[40.0, 41.0, 42.0, f64::NAN]));
        assert!(is_plausible(&[40.0, 41.0, 42.0, 120.0]));
    }

    #[test]
    fn a_constant_zone_stays_pending_and_unreported() {
        let mut zone = ZoneTracker::new();
        for _ in 0..30 {
            assert!(!zone.observe(27.8));
        }
        assert_eq!(zone.state(), ZoneState::Pending);
    }

    #[test]
    fn a_zone_becomes_trusted_after_it_varies() {
        let mut zone = ZoneTracker::new();
        for _ in 0..3 {
            assert!(!zone.observe(40.0));
        }
        assert_eq!(zone.state(), ZoneState::Pending);
        assert!(zone.observe(41.0));
        assert_eq!(zone.state(), ZoneState::Trusted);
    }

    #[test]
    fn a_trusted_zone_keeps_reporting_through_constant_readings() {
        let mut zone = ZoneTracker::new();
        for value in VARYING {
            zone.observe(value);
        }
        // Long enough that the variation has left the history window.
        for _ in 0..30 {
            assert!(zone.observe(42.0));
        }
        assert!(!is_plausible(zone.history()));
        assert_eq!(zone.state(), ZoneState::Trusted);
    }

    #[test]
    fn a_trusted_zone_hides_out_of_range_ticks_and_resumes() {
        let mut zone = ZoneTracker::new();
        for value in VARYING {
            zone.observe(value);
        }
        assert!(!zone.observe(121.0));
        assert!(!zone.observe(f64::NAN));
        assert_eq!(zone.state(), ZoneState::Trusted);
        assert!(zone.observe(42.0));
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
        assert_eq!(unavailable_reason_on(true, None), None);
        assert_eq!(
            unavailable_reason_on(false, None).as_deref(),
            Some("No usable thermal zone reported by this PC's firmware")
        );
    }

    #[test]
    fn the_reason_on_a_virtual_machine_names_the_hypervisor() {
        assert_eq!(
            unavailable_reason_on(true, Some(VirtualMachine::Qemu)),
            None
        );
        let reason = unavailable_reason_on(false, Some(VirtualMachine::Qemu)).unwrap();
        assert!(reason.starts_with("This PC is a virtual machine (QEMU)"));
    }
}
