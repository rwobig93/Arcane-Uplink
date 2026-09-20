//! Optional NVIDIA NVML GPU source. `nvml-wrapper` dynamically loads
//! `nvml.dll` at runtime (no link-time dependency), so it is always compiled
//! in; [`nvml_available`] gates *use* of it - probing the driver directory
//! for `nvml.dll` first avoids paying NVML's DLL-load cost on machines with
//! no NVIDIA driver installed. When absent, the sampler falls back silently
//! to PDH-only GPU metrics.

use std::path::{Path, PathBuf};

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use uplink_proto::resources::GpuStats;

use crate::error::SourceError;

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
}

impl NvmlSource {
    /// Probes for `nvml.dll` and initialises NVML only if present. Returns
    /// `None` (never an error) on any absence/failure - GPU metrics are
    /// optional everywhere.
    pub fn probe() -> Option<Self> {
        if !nvml_available() {
            return None;
        }
        Nvml::init().ok().map(|nvml| Self { nvml })
    }

    pub fn sample(&self) -> Result<Vec<NvmlDevice>, SourceError> {
        let count = self
            .nvml
            .device_count()
            .map_err(|err| SourceError::Unavailable(err.to_string()))?;
        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            let device = self
                .nvml
                .device_by_index(index)
                .map_err(|err| SourceError::Unavailable(err.to_string()))?;
            let name = device.name().unwrap_or_else(|_| format!("gpu{index}"));
            let utilization = device.utilization_rates().ok();
            let memory = device.memory_info().ok();
            let temperature = device.temperature(TemperatureSensor::Gpu).ok();
            out.push(NvmlDevice {
                pci_device_id: device.pci_info().ok().map(|pci| pci.pci_device_id),
                stats: GpuStats {
                    index,
                    name,
                    util_pct: utilization.map(|u| u.gpu as f64),
                    memory_used_bytes: memory.as_ref().map(|m| m.used),
                    memory_total_bytes: memory.as_ref().map(|m| m.total),
                    temperature_c: temperature.map(f64::from),
                },
            });
        }
        Ok(out)
    }
}
