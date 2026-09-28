//! Optional NVIDIA NVML GPU source. `nvml-wrapper` dynamically loads
//! `nvml.dll` at runtime (no link-time dependency), so it is always compiled
//! in; [`nvml_available`] gates *use* of it - probing the driver directory
//! for `nvml.dll` first avoids paying NVML's DLL-load cost on machines with
//! no NVIDIA driver installed. When absent, the sampler falls back silently
//! to PDH-only GPU metrics.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use uplink_proto::resources::GpuStats;

use crate::error::SourceError;

/// Carries a reading forward across up to [`LastGood::MAX_CONSECUTIVE_MISSES`]
/// consecutive misses before reporting unknown (`None`) again.
///
/// NVML occasionally misses a single tick's `utilization_rates`/
/// `memory_info`/`temperature` read under load without the underlying metric
/// having actually gone away - unlike PDH's difference counters, NVML gives
/// no "not ready yet" signal to distinguish that from a genuine loss, so the
/// old per-tick `.ok()` reported an immediate `None` (rendered as a gap) on
/// every transient miss. Holding the true last value for a couple of ticks
/// absorbs that without ever fabricating a reading once a metric has
/// genuinely stopped reporting - generic so one implementation covers
/// temperature, utilisation and memory in [`NvmlSource::sample`].
#[derive(Debug, Clone)]
struct LastGood<T> {
    value: Option<T>,
    consecutive_misses: u32,
}

impl<T> LastGood<T> {
    fn new() -> Self {
        Self {
            value: None,
            consecutive_misses: 0,
        }
    }
}

impl<T> Default for LastGood<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> LastGood<T> {
    /// Consecutive misses a stale value is still reported for before this
    /// yields `None`.
    const MAX_CONSECUTIVE_MISSES: u32 = 2;

    /// Feeds one tick's reading (`Some` on a genuine read, `None` on a miss)
    /// and returns what the caller should report for this tick.
    fn update(&mut self, reading: Option<T>) -> Option<T> {
        match reading {
            Some(value) => {
                self.consecutive_misses = 0;
                self.value = Some(value.clone());
                Some(value)
            }
            None if self.consecutive_misses < Self::MAX_CONSECUTIVE_MISSES => {
                self.consecutive_misses += 1;
                self.value.clone()
            }
            None => {
                // Past the tolerance window: unknown, not a reading several
                // ticks stale.
                self.value = None;
                None
            }
        }
    }
}

/// Per-device miss-tolerance state, keyed by NVML device index in
/// [`NvmlSource::last_good`]. NVML device indices are stable for the life of
/// the process (enumeration order does not change without a driver/hardware
/// change mid-run), so the index is a safe cache key across ticks.
#[derive(Debug, Default)]
struct DeviceLastGood {
    util_pct: LastGood<f64>,
    memory: LastGood<(u64, u64)>,
    temperature_c: LastGood<f64>,
}

/// One NVML device plus the PCI id that ties it back to a DXGI adapter.
///
/// NVML has no notion of an adapter LUID and its own device indices are in
/// PCI-bus order, which is not DXGI's enumeration order. The PCI
/// `(device_id << 16) | vendor_id` pair is the one identifier both APIs
/// report, so [`super::gpu::AdapterTable`] matches on it rather than assuming
/// NVML index N is adapter N.
#[derive(Debug, Clone)]
pub struct NvmlDevice {
    pub pci_device_id: Option<u32>,
    pub stats: GpuStats,
}

/// `nvml.dll` ships alongside the NVIDIA display driver in `System32`.
fn nvml_dll_path() -> PathBuf {
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    Path::new(&system_root).join("System32").join("nvml.dll")
}

pub fn nvml_available() -> bool {
    nvml_dll_path().is_file()
}

/// Live NVML session. Only ever constructed after [`nvml_available`] passes.
pub struct NvmlSource {
    nvml: Nvml,
    /// Per-device miss tolerance, `RefCell`-wrapped so [`Self::sample`] can
    /// stay `&self` (its caller, `gpu.rs`'s `read_tick`, is itself `&self`)
    /// while still carrying state across ticks.
    last_good: RefCell<HashMap<u32, DeviceLastGood>>,
}

impl NvmlSource {
    /// Probes for `nvml.dll` and initialises NVML only if present. Returns
    /// `None` (never an error) on any absence/failure - GPU metrics are
    /// optional everywhere.
    pub fn probe() -> Option<Self> {
        if !nvml_available() {
            return None;
        }
        Nvml::init().ok().map(|nvml| Self {
            nvml,
            last_good: RefCell::new(HashMap::new()),
        })
    }

    pub fn sample(&self) -> Result<Vec<NvmlDevice>, SourceError> {
        let count = self
            .nvml
            .device_count()
            .map_err(|err| SourceError::Unavailable(err.to_string()))?;
        let mut out = Vec::with_capacity(count as usize);
        let mut last_good = self.last_good.borrow_mut();
        for index in 0..count {
            let device = self
                .nvml
                .device_by_index(index)
                .map_err(|err| SourceError::Unavailable(err.to_string()))?;
            let name = device.name().unwrap_or_else(|_| format!("gpu{index}"));

            let utilization = device.utilization_rates();
            if let Err(err) = &utilization {
                tracing::debug!(index, error = %err, "NVML utilization_rates read failed");
            }
            let memory = device.memory_info();
            if let Err(err) = &memory {
                tracing::debug!(index, error = %err, "NVML memory_info read failed");
            }
            let temperature = device.temperature(TemperatureSensor::Gpu);
            if let Err(err) = &temperature {
                tracing::debug!(index, error = %err, "NVML temperature read failed");
            }

            // Each miss is held against the last good reading for up to
            // `LastGood::MAX_CONSECUTIVE_MISSES` ticks rather than reported
            // as an immediate gap - see the module doc on [`LastGood`].
            let state = last_good.entry(index).or_default();
            let util_pct = state
                .util_pct
                .update(utilization.ok().map(|u| u.gpu as f64));
            let memory_reading = state.memory.update(memory.ok().map(|m| (m.used, m.total)));
            let temperature_c = state.temperature_c.update(temperature.ok().map(f64::from));

            out.push(NvmlDevice {
                pci_device_id: device.pci_info().ok().map(|pci| pci.pci_device_id),
                stats: GpuStats {
                    index,
                    name,
                    util_pct,
                    memory_used_bytes: memory_reading.map(|(used, _)| used),
                    memory_total_bytes: memory_reading.map(|(_, total)| total),
                    temperature_c,
                },
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh reading always passes straight through.
    #[test]
    fn last_good_returns_a_fresh_reading_immediately() {
        let mut last_good = LastGood::new();
        assert_eq!(last_good.update(Some(42.0)), Some(42.0));
    }

    /// The regression this item fixes: a single NVML miss used to report an
    /// immediate gap. Up to two consecutive misses must instead hold the
    /// last real reading, then the third yields `None` - unknown, never a
    /// stale number reported forever.
    #[test]
    fn last_good_holds_through_two_consecutive_misses_then_yields_none() {
        let mut last_good = LastGood::new();
        assert_eq!(last_good.update(Some(55.0)), Some(55.0));
        assert_eq!(last_good.update(None), Some(55.0), "miss 1 of 2 held");
        assert_eq!(last_good.update(None), Some(55.0), "miss 2 of 2 held");
        assert_eq!(last_good.update(None), None, "miss 3 exceeds the tolerance");
        assert_eq!(last_good.update(None), None, "stays unknown, not stale");
    }

    /// A fresh reading between misses resets the streak, so the tolerance
    /// window is per run of consecutive misses, not a lifetime budget.
    #[test]
    fn last_good_resets_the_miss_streak_on_a_fresh_reading() {
        let mut last_good = LastGood::new();
        last_good.update(Some(1.0));
        last_good.update(None); // miss 1 of 2
        assert_eq!(
            last_good.update(Some(2.0)),
            Some(2.0),
            "fresh reading resets streak"
        );
        assert_eq!(last_good.update(None), Some(2.0), "miss 1 of 2 held again");
        assert_eq!(last_good.update(None), Some(2.0), "miss 2 of 2 held again");
        assert_eq!(last_good.update(None), None, "miss 3 exceeds the tolerance");
    }

    /// Never having seen a reading is unknown, not zero.
    #[test]
    fn last_good_with_no_reading_ever_seen_stays_none() {
        let mut last_good: LastGood<f64> = LastGood::new();
        assert_eq!(last_good.update(None), None);
    }
}
