//! Optional NVIDIA NVML GPU source (Linux). Same rationale as
//! `windows::nvml`: `nvml-wrapper` dynamically loads `libnvidia-ml.so.1` via
//! `dlopen`, so it's always compiled in; [`nvml_available`] probes common
//! library paths first so we never pay the `dlopen` cost on machines with no
//! NVIDIA driver installed, and fall back silently to amdgpu/no-GPU data
//! otherwise.

use std::path::Path;

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::Nvml;
use uplink_proto::resources::GpuStats;

use crate::error::SourceError;

const CANDIDATE_LIBRARY_PATHS: &[&str] = &[
    "/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.1",
    "/usr/lib64/libnvidia-ml.so.1",
    "/usr/lib/libnvidia-ml.so.1",
    "/usr/lib/wsl/lib/libnvidia-ml.so.1",
];

pub fn nvml_available() -> bool {
    CANDIDATE_LIBRARY_PATHS
        .iter()
        .any(|p| Path::new(p).is_file())
}

pub struct NvmlSource {
    nvml: Nvml,
}

impl NvmlSource {
    pub fn probe() -> Option<Self> {
        if !nvml_available() {
            return None;
        }
        Nvml::init().ok().map(|nvml| Self { nvml })
    }

    pub fn sample(&self) -> Result<Vec<GpuStats>, SourceError> {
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
            out.push(GpuStats {
                index,
                name,
                util_pct: utilization.map(|u| u.gpu as f64),
                memory_used_bytes: memory.as_ref().map(|m| m.used),
                memory_total_bytes: memory.as_ref().map(|m| m.total),
                temperature_c: temperature.map(f64::from),
            });
        }
        Ok(out)
    }
}
