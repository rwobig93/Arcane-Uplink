//! PDH-backed GPU source: `\GPU Engine(*)\Utilization Percentage` and
//! `\GPU Process Memory(*)\Dedicated Usage`, aggregated per physical adapter
//! and per process. Falls back to [`super::nvml::NvmlSource`] for GPU name /
//! total memory when NVML is available (PDH exposes neither).

use std::collections::HashMap;

use uplink_proto::resources::GpuStats;
use windows::Win32::System::Performance::PDH_HCOUNTER;

use super::nvml::NvmlSource;
use super::pdh::{
    parse_gpu_engine_type, parse_gpu_instance_pid, parse_gpu_phys_index, sync_wildcard_counters,
    PdhQuery, GPU_ENGINE_UTIL_PATH, GPU_PROCESS_MEMORY_PATH,
};
use crate::error::SourceError;

/// Per-process GPU stats folded into `ResourceSnapshot::top_processes`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessGpuUsage {
    pub gpu_pct: Option<f64>,
    pub memory_bytes: Option<u64>,
}

pub struct PdhGpuSource {
    query: PdhQuery,
    engine_counters: HashMap<String, PDH_HCOUNTER>,
    memory_counters: HashMap<String, PDH_HCOUNTER>,
    nvml: Option<NvmlSource>,
}

// Counter handles are opaque pointers owned exclusively by this struct and
// only ever touched from the single blocking-task thread driving the
// sampler, same reasoning as `PdhQuery`.
unsafe impl Send for PdhGpuSource {}

impl PdhGpuSource {
    pub fn open() -> Result<Self, SourceError> {
        Ok(Self {
            query: PdhQuery::open()?,
            engine_counters: HashMap::new(),
            memory_counters: HashMap::new(),
            nvml: NvmlSource::probe(),
        })
    }

    /// Re-expands both wildcard paths, adding counters for newly seen
    /// instances and dropping ones that vanished (process exited), then
    /// collects one round of data. Utilization is a difference counter, so
    /// the first sample after a given instance appears reports `None` -
    /// callers just see a slightly delayed value for brand-new processes,
    /// never a hard error.
    fn refresh_counter_sets(&mut self) -> Result<(), SourceError> {
        sync_wildcard_counters(
            &mut self.query,
            &mut self.engine_counters,
            GPU_ENGINE_UTIL_PATH,
        )?;
        sync_wildcard_counters(
            &mut self.query,
            &mut self.memory_counters,
            GPU_PROCESS_MEMORY_PATH,
        )?;
        self.query.collect()
    }

    /// Aggregate GPU stats per physical adapter index, plus per-pid usage
    /// for the sampler to attach to its process table.
    pub fn sample(
        &mut self,
    ) -> Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError> {
        self.refresh_counter_sets()?;

        let mut util_by_adapter: HashMap<u32, f64> = HashMap::new();
        let mut util_by_pid: HashMap<u32, f64> = HashMap::new();
        for (instance, counter) in &self.engine_counters {
            let Some(value) = PdhQuery::formatted_value(*counter)? else {
                continue;
            };
            // GPU Engine 3D/Compute/Copy/VideoDecode instances each report
            // 0-100; a physical adapter's overall load is its busiest engine.
            if parse_gpu_engine_type(instance).is_some() {
                if let Some(adapter) = parse_gpu_phys_index(instance) {
                    let entry = util_by_adapter.entry(adapter).or_default();
                    *entry = f64::max(*entry, value);
                }
            }
            if let Some(pid) = parse_gpu_instance_pid(instance) {
                let entry = util_by_pid.entry(pid).or_default();
                *entry = (*entry + value).min(100.0);
            }
        }

        let mut memory_by_pid: HashMap<u32, u64> = HashMap::new();
        let mut memory_by_adapter: HashMap<u32, u64> = HashMap::new();
        for (instance, counter) in &self.memory_counters {
            let Some(value) = PdhQuery::formatted_value(*counter)? else {
                continue;
            };
            let bytes = value.max(0.0) as u64;
            if let Some(pid) = parse_gpu_instance_pid(instance) {
                *memory_by_pid.entry(pid).or_default() += bytes;
            }
            if let Some(adapter) = parse_gpu_phys_index(instance) {
                *memory_by_adapter.entry(adapter).or_default() += bytes;
            }
        }

        let nvml_by_index: HashMap<u32, GpuStats> = self
            .nvml
            .as_ref()
            .and_then(|nvml| nvml.sample().ok())
            .map(|stats| stats.into_iter().map(|g| (g.index, g)).collect())
            .unwrap_or_default();

        let mut adapters: Vec<u32> = util_by_adapter
            .keys()
            .chain(memory_by_adapter.keys())
            .chain(nvml_by_index.keys())
            .copied()
            .collect();
        adapters.sort_unstable();
        adapters.dedup();

        let gpus = adapters
            .into_iter()
            .map(|index| {
                let nvml = nvml_by_index.get(&index);
                GpuStats {
                    index,
                    name: nvml
                        .map(|g| g.name.clone())
                        .unwrap_or_else(|| format!("GPU {index}")),
                    util_pct: util_by_adapter
                        .get(&index)
                        .copied()
                        .or_else(|| nvml.and_then(|g| g.util_pct)),
                    memory_used_bytes: memory_by_adapter
                        .get(&index)
                        .copied()
                        .or_else(|| nvml.and_then(|g| g.memory_used_bytes)),
                    memory_total_bytes: nvml.and_then(|g| g.memory_total_bytes),
                    temperature_c: nvml.and_then(|g| g.temperature_c),
                }
            })
            .collect();

        let mut per_process: HashMap<u32, ProcessGpuUsage> = HashMap::new();
        for (pid, pct) in util_by_pid {
            per_process.entry(pid).or_default().gpu_pct = Some(pct);
        }
        for (pid, bytes) in memory_by_pid {
            per_process.entry(pid).or_default().memory_bytes = Some(bytes);
        }

        Ok((gpus, per_process))
    }
}
