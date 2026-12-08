//! GPU metrics for Windows: adapter-wide utilization and VRAM, plus the
//! per-process usage the process table consumes.
//!
//! Sources, and why each one:
//! - **Utilization**: `\GPU Engine(*)\Utilization Percentage`. Matching Task
//!   Manager: readings are summed within an engine type first (concurrent
//!   contributors - multiple processes on the same engine, or hardware
//!   scheduling splitting one type across several `eng_N` queues - are
//!   additive), each type's sum is clamped to 100, then an adapter's overall
//!   load is the max across its engine-type sums (3D/Compute/Copy/
//!   VideoDecode). It is NOT a flat max across every individual instance
//!   regardless of type - that under-reports whenever load is spread across
//!   concurrent same-type instances. See [`aggregate_engine_util`].
//! - **VRAM in use**: `\GPU Adapter Memory(*)\Dedicated Usage`, which is
//!   ADAPTER-WIDE. It is deliberately not the sum of the per-process
//!   `\GPU Process Memory(*)\Dedicated Usage` values - that sum double-counts
//!   shared allocations and does not settle back down when a process frees
//!   GPU resources (KB4490156). Measured end to end on an RTX 5090 in a
//!   single tick: this counter read 3489 MB, an independent `Get-Counter`
//!   read of the same counter at the same moment read 3489 MB, and the old
//!   per-process sum read 4954 MB against a machine genuinely at ~3.5 GB.
//! - **VRAM capacity**: DXGI `DXGI_ADAPTER_DESC1::DedicatedVideoMemory` (see
//!   [`super::dxgi`]) - the same adapter-wide figure Task Manager divides by,
//!   and available on every vendor. NVML's total is only a fallback, so used
//!   and total no longer come from unrelated APIs and total is no longer
//!   `None` on non-NVIDIA hardware.
//! - **Per-process usage**: still `\GPU Process Memory(*)`, which is what
//!   that counter is for.
//! - **Temperature / NVIDIA detail**: [`super::nvml::NvmlSource`], matched to
//!   an adapter by PCI id rather than by index. Adapters NVML does not cover
//!   fall back to the WDDM adapter perf data ([`super::d3dkmt`]), keyed by LUID.
//!
//! [`AdapterTable`] owns adapter identity. Slots are append-only and keyed by
//! LUID, so `gpus[i]` refers to the same physical adapter for the life of the
//! process even across a tick where an adapter reports nothing. It also holds
//! the pure aggregation logic, driven directly by the tests below without a
//! PDH session or a GPU.

use std::collections::{HashMap, HashSet, VecDeque};

use uplink_proto::resources::GpuStats;
use windows::Win32::System::Performance::PDH_HCOUNTER;

use super::d3dkmt::AdapterPerf;
use super::dxgi::{AdapterLuid, DxgiAdapter};
use super::nvml::{NvmlDevice, NvmlSource};
use super::pdh::{
    parse_gpu_engine_type, parse_gpu_instance_pid, parse_gpu_luid, sync_wildcard_counters,
    PdhQuery, GPU_ADAPTER_MEMORY_PATH, GPU_ENGINE_UTIL_PATH, GPU_PROCESS_MEMORY_PATH,
};
use crate::error::SourceError;

/// Per-process GPU stats folded into `ResourceSnapshot::top_processes`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProcessGpuUsage {
    pub gpu_pct: Option<f64>,
    pub memory_bytes: Option<u64>,
}

/// One tick's readings, already parsed out of PDH and NVML and keyed by
/// adapter LUID. Holds no Windows handles, which is what makes
/// [`AdapterTable::build`] testable on any machine.
#[derive(Debug, Clone, Default)]
pub struct GpuTick {
    /// Per adapter: the max, across engine types, of each type's summed
    /// same-type instances (see [`aggregate_engine_util`]), 0-100.
    pub util_pct: HashMap<AdapterLuid, f64>,
    /// Adapter-wide dedicated VRAM in use. An adapter absent from this map is
    /// unknown for this tick, never zero.
    pub dedicated_used_bytes: HashMap<AdapterLuid, u64>,
    /// Kernel-reported adapter temperature, Celsius. Only used where NVML has
    /// no reading for the adapter.
    pub temperature_c: HashMap<AdapterLuid, f64>,
    pub nvml: Vec<NvmlDevice>,
    pub per_process: HashMap<u32, ProcessGpuUsage>,
}

impl GpuTick {
    fn adapter_luids(&self) -> impl Iterator<Item = AdapterLuid> + '_ {
        self.util_pct
            .keys()
            .chain(self.dedicated_used_bytes.keys())
            .chain(self.temperature_c.keys())
            .copied()
    }
}

/// One remembered adapter. Never removed once seen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AdapterSlot {
    luid: AdapterLuid,
    name: String,
    /// Dedicated VRAM capacity from DXGI; `None` until DXGI describes this
    /// adapter (or forever, if it never does).
    memory_total_bytes: Option<u64>,
    /// `(device_id << 16) | vendor_id`, the shape NVML reports.
    pci_device_id: Option<u32>,
}

/// The adapter list, remembered across ticks.
///
/// Rebuilding the list every tick from whichever LUIDs happened to report is
/// what let `gpus[0]` silently change meaning when an adapter dropped out for
/// a tick. Slots here are append-only: an adapter that stops reporting keeps
/// its index and reports `None` metrics.
#[derive(Debug, Default)]
pub struct AdapterTable {
    slots: Vec<AdapterSlot>,
    /// LUIDs DXGI flagged as software (WARP / Microsoft Basic Render Driver).
    /// They report GPU counters but are not a GPU, and on a machine with one
    /// real card they would otherwise occupy a slot next to it.
    software: HashSet<AdapterLuid>,
}

impl AdapterTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_known_adapters(&self) -> bool {
        !self.slots.is_empty()
    }

    /// LUIDs of every remembered (non-software) adapter.
    pub fn luids(&self) -> Vec<AdapterLuid> {
        self.slots.iter().map(|slot| slot.luid).collect()
    }

    /// Folds a DXGI enumeration in: new hardware adapters are appended in
    /// DXGI order (index 0 is the desktop's adapter), and adapters already
    /// known - including ones first seen through PDH - pick up their real
    /// name, capacity and PCI id without moving slot.
    pub fn absorb_dxgi(&mut self, adapters: &[DxgiAdapter]) {
        for adapter in adapters {
            if adapter.software {
                self.software.insert(adapter.luid);
                self.slots.retain(|slot| slot.luid != adapter.luid);
                continue;
            }
            let Some(index) = self.ensure(adapter.luid) else {
                continue;
            };
            let slot = &mut self.slots[index];
            slot.name = adapter.name.clone();
            slot.memory_total_bytes = adapter.dedicated_video_memory_bytes;
            slot.pci_device_id =
                Some(((adapter.device_id & 0xFFFF) << 16) | (adapter.vendor_id & 0xFFFF));
        }
    }

    /// Slot index for `luid`, appending a placeholder for an adapter seen for
    /// the first time. `None` for known software adapters.
    fn ensure(&mut self, luid: AdapterLuid) -> Option<usize> {
        if self.software.contains(&luid) {
            return None;
        }
        if let Some(index) = self.slots.iter().position(|slot| slot.luid == luid) {
            return Some(index);
        }
        self.slots.push(AdapterSlot {
            luid,
            name: format!("GPU {}", self.slots.len()),
            memory_total_bytes: None,
            pci_device_id: None,
        });
        Some(self.slots.len() - 1)
    }

    /// `true` when `tick` mentions an adapter this table has never described,
    /// i.e. a re-read of DXGI would tell us something new.
    pub fn needs_dxgi_refresh(&self, tick: &GpuTick) -> bool {
        tick.adapter_luids().any(|luid| {
            !self.software.contains(&luid)
                && !self
                    .slots
                    .iter()
                    .any(|slot| slot.luid == luid && slot.pci_device_id.is_some())
        })
    }

    /// Emits one [`GpuStats`] per remembered adapter, in stable slot order.
    pub fn build(&mut self, tick: &GpuTick) -> Vec<GpuStats> {
        for luid in tick.adapter_luids().collect::<Vec<_>>() {
            self.ensure(luid);
        }
        let nvml = self.match_nvml(&tick.nvml);
        self.slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                let nvml = nvml.get(&index).copied();
                GpuStats {
                    index: index as u32,
                    name: slot.name.clone(),
                    util_pct: tick
                        .util_pct
                        .get(&slot.luid)
                        .copied()
                        .or_else(|| nvml.and_then(|device| device.stats.util_pct)),
                    // Adapter-wide PDH first, NVML only as a fallback. Never
                    // the sum of the per-process counter, which is what
                    // over-reported by ~40%.
                    memory_used_bytes: tick
                        .dedicated_used_bytes
                        .get(&slot.luid)
                        .copied()
                        .or_else(|| nvml.and_then(|device| device.stats.memory_used_bytes)),
                    // DXGI capacity first so used and total describe the same
                    // adapter-wide pool; NVML total only where DXGI never
                    // described this adapter.
                    memory_total_bytes: slot
                        .memory_total_bytes
                        .or_else(|| nvml.and_then(|device| device.stats.memory_total_bytes)),
                    // NVML stays authoritative for NVIDIA; the kernel perf data
                    // covers every other vendor.
                    temperature_c: nvml
                        .and_then(|device| device.stats.temperature_c)
                        .or_else(|| tick.temperature_c.get(&slot.luid).copied()),
                }
            })
            .collect()
    }

    /// Every remembered adapter with every metric `None`: what a tick whose
    /// GPU read failed looks like. An empty list would read downstream as
    /// "this machine has no GPU", which is a different claim.
    pub fn unknown(&self) -> Vec<GpuStats> {
        self.slots
            .iter()
            .enumerate()
            .map(|(index, slot)| GpuStats {
                index: index as u32,
                name: slot.name.clone(),
                util_pct: None,
                memory_used_bytes: None,
                memory_total_bytes: None,
                temperature_c: None,
            })
            .collect()
    }

    /// Maps slot index -> NVML device by PCI id. Two identical cards share a
    /// PCI id, so same-id devices are handed out in enumeration order - a
    /// guess, but a deterministic one that does not change between ticks.
    fn match_nvml<'a>(&self, devices: &'a [NvmlDevice]) -> HashMap<usize, &'a NvmlDevice> {
        let mut by_pci: HashMap<u32, VecDeque<&NvmlDevice>> = HashMap::new();
        for device in devices {
            if let Some(id) = device.pci_device_id {
                by_pci.entry(id).or_default().push_back(device);
            }
        }
        let mut matched = HashMap::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(pci) = slot.pci_device_id else {
                continue;
            };
            if let Some(device) = by_pci.get_mut(&pci).and_then(VecDeque::pop_front) {
                matched.insert(index, device);
            }
        }
        matched
    }
}

/// The GPU half of a tick, as [`super::sampler::WindowsResourceSampler`] sees
/// it.
///
/// A trait rather than a concrete type purely so the sampler's failure path
/// is reachable from a test: [`PdhGpuSource`] needs a live PDH session and an
/// adapter, so without this seam "a failed GPU read must not look like no
/// GPU" could only be asserted on hardware. Dispatch cost is one vtable call
/// per sampling tick.
pub trait GpuSource: Send {
    /// Adapter-wide stats in stable slot order, plus per-pid usage.
    fn sample(&mut self) -> Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError>;

    /// Every adapter this source knows about, every metric `None` - the shape
    /// of a tick whose read failed.
    fn unknown_snapshot(&self) -> Vec<GpuStats>;

    /// Whether the machine has any adapter at all, independent of whether the
    /// current tick could be read. Backs `gpu_available`.
    fn has_known_adapters(&self) -> bool;
}

pub struct PdhGpuSource {
    query: PdhQuery,
    engine_counters: HashMap<String, PDH_HCOUNTER>,
    memory_counters: HashMap<String, PDH_HCOUNTER>,
    adapter_memory_counters: HashMap<String, PDH_HCOUNTER>,
    adapters: AdapterTable,
    nvml: Option<NvmlSource>,
    adapter_perf: AdapterPerf,
}

// Counter handles are opaque pointers owned exclusively by this struct and
// only ever touched from the single blocking-task thread driving the
// sampler, same reasoning as `PdhQuery`.
unsafe impl Send for PdhGpuSource {}

impl PdhGpuSource {
    pub fn open() -> Result<Self, SourceError> {
        let mut adapters = AdapterTable::new();
        // Seeding from DXGI up front fixes the adapter order (and drops
        // software adapters) before any counter is read, so slot 0 is the
        // desktop's adapter rather than whichever LUID PDH happened to name
        // first. A failure here is not fatal: PDH still names its adapters.
        match DxgiAdapter::enumerate() {
            Ok(found) => adapters.absorb_dxgi(&found),
            Err(err) => tracing::debug!(error = %err, "DXGI adapter enumeration unavailable"),
        }
        Ok(Self {
            query: PdhQuery::open()?,
            engine_counters: HashMap::new(),
            memory_counters: HashMap::new(),
            adapter_memory_counters: HashMap::new(),
            adapters,
            nvml: NvmlSource::probe(),
            adapter_perf: AdapterPerf::new(),
        })
    }

    /// Re-expands the wildcard paths, adding counters for newly seen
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
        sync_wildcard_counters(
            &mut self.query,
            &mut self.adapter_memory_counters,
            GPU_ADAPTER_MEMORY_PATH,
        )?;
        self.query.collect()
    }

    fn read_tick(&mut self) -> Result<GpuTick, SourceError> {
        let mut tick = GpuTick::default();
        let mut util_by_pid: HashMap<u32, f64> = HashMap::new();
        let mut engine_readings: Vec<(AdapterLuid, &str, f64)> = Vec::new();

        for (instance, counter) in &self.engine_counters {
            let Some(value) = PdhQuery::formatted_value(*counter)? else {
                continue;
            };
            // GPU Engine 3D/Compute/Copy/VideoDecode instances each report
            // 0-100 for their own eng_N queue; folded into `tick.util_pct`
            // below by `aggregate_engine_util` (sum same-type instances, then
            // max across types).
            if let Some(engine_type) = parse_gpu_engine_type(instance) {
                if let Some(luid) = parse_gpu_luid(instance) {
                    engine_readings.push((luid, engine_type, value));
                }
            }
            if let Some(pid) = parse_gpu_instance_pid(instance) {
                let entry = util_by_pid.entry(pid).or_default();
                *entry = (*entry + value).min(100.0);
            }
        }
        tick.util_pct = aggregate_engine_util(engine_readings);

        let mut memory_by_pid: HashMap<u32, u64> = HashMap::new();
        for (instance, counter) in &self.memory_counters {
            let Some(bytes) = PdhQuery::formatted_value(*counter)?.and_then(counter_bytes) else {
                continue;
            };
            if let Some(pid) = parse_gpu_instance_pid(instance) {
                *memory_by_pid.entry(pid).or_default() += bytes;
            }
        }

        for (instance, counter) in &self.adapter_memory_counters {
            let Some(bytes) = PdhQuery::formatted_value(*counter)?.and_then(counter_bytes) else {
                continue;
            };
            if let Some(luid) = parse_gpu_luid(instance) {
                // Summed across `phys_N` nodes of one LUID only - linked
                // adapters (LDA/SLI) expose one instance per physical node
                // and those pools are disjoint. This is not the per-process
                // summation that caused the over-report.
                *tick.dedicated_used_bytes.entry(luid).or_default() += bytes;
            }
        }

        tick.nvml = self
            .nvml
            .as_ref()
            .and_then(|nvml| nvml.sample().ok())
            .unwrap_or_default();

        tick.temperature_c = self.adapter_perf.temperatures(&self.adapters.luids());

        for (pid, pct) in util_by_pid {
            tick.per_process.entry(pid).or_default().gpu_pct = Some(pct);
        }
        for (pid, bytes) in memory_by_pid {
            tick.per_process.entry(pid).or_default().memory_bytes = Some(bytes);
        }
        Ok(tick)
    }
}

impl GpuSource for PdhGpuSource {
    fn sample(&mut self) -> Result<(Vec<GpuStats>, HashMap<u32, ProcessGpuUsage>), SourceError> {
        self.refresh_counter_sets()?;
        let tick = self.read_tick()?;
        if self.adapters.needs_dxgi_refresh(&tick) {
            // Only on first sight of an adapter PDH knows about and DXGI has
            // not described - a hot-plugged eGPU, or DXGI having failed at
            // open. Never on the steady-state path.
            match DxgiAdapter::enumerate() {
                Ok(found) => self.adapters.absorb_dxgi(&found),
                Err(err) => tracing::debug!(error = %err, "DXGI adapter refresh failed"),
            }
        }
        let gpus = self.adapters.build(&tick);
        Ok((gpus, tick.per_process))
    }

    fn unknown_snapshot(&self) -> Vec<GpuStats> {
        self.adapters.unknown()
    }

    fn has_known_adapters(&self) -> bool {
        self.adapters.has_known_adapters()
    }
}

/// A byte counter cannot be negative. A negative (or non-finite) reading means
/// PDH gave us something we cannot interpret, which is unknown - not zero.
fn counter_bytes(value: f64) -> Option<u64> {
    (value >= 0.0 && value.is_finite()).then_some(value as u64)
}

/// Folds `(adapter, engine type, utilization)` readings into `GpuTick.util_pct`,
/// matching Task Manager's two-step rule: sum readings sharing an engine type
/// (concurrent contributors - multiple processes on the same engine, or
/// hardware scheduling splitting one type across several `eng_N` queues - are
/// additive), clamp each type's sum to 100, then take the max across an
/// adapter's engine-type sums. The clamp exists because concurrent same-type
/// queues can sum past 100 on some drivers: hardware scheduling splitting one
/// engine across queues does not guarantee each queue's reported percentage
/// is mutually exclusive.
///
/// Pure and PDH-free so the arithmetic is pinned directly against fixture
/// data in the tests below, without a live GPU.
fn aggregate_engine_util<'a>(
    readings: impl IntoIterator<Item = (AdapterLuid, &'a str, f64)>,
) -> HashMap<AdapterLuid, f64> {
    let mut by_type: HashMap<(AdapterLuid, &'a str), f64> = HashMap::new();
    for (luid, engine_type, value) in readings {
        *by_type.entry((luid, engine_type)).or_default() += value;
    }
    let mut by_adapter: HashMap<AdapterLuid, f64> = HashMap::new();
    for ((luid, _engine_type), sum) in by_type {
        let clamped = sum.min(100.0);
        let entry = by_adapter.entry(luid).or_default();
        *entry = f64::max(*entry, clamped);
    }
    by_adapter
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL_GPU: AdapterLuid = AdapterLuid::new(0, 0x0001_0ca6);
    const SECOND_GPU: AdapterLuid = AdapterLuid::new(0, 0x0002_0000);
    const BASIC_RENDER: AdapterLuid = AdapterLuid::new(0, 0x0001_479c);
    const VRAM_32GB: u64 = 33_749_270_528;
    /// The adapter-wide reading measured on the reporting machine: 3611 MB.
    const ADAPTER_WIDE_USED: u64 = 3_786_506_240;

    fn dxgi(luid: AdapterLuid, name: &str, dedicated: Option<u64>, software: bool) -> DxgiAdapter {
        DxgiAdapter {
            luid,
            name: name.to_string(),
            dedicated_video_memory_bytes: dedicated,
            vendor_id: 0x10DE,
            device_id: 0x2B85,
            software,
        }
    }

    fn table_with_real_gpu() -> AdapterTable {
        let mut table = AdapterTable::new();
        table.absorb_dxgi(&[
            dxgi(REAL_GPU, "NVIDIA GeForce RTX 5090", Some(VRAM_32GB), false),
            dxgi(BASIC_RENDER, "Microsoft Basic Render Driver", None, true),
        ]);
        table
    }

    /// Test 1. The figure the user sees must come from the adapter-wide
    /// counter, not from adding up what every GPU process claims.
    #[test]
    fn system_vram_total_ignores_the_per_process_sum() {
        let mut table = table_with_real_gpu();
        let mut tick = GpuTick {
            dedicated_used_bytes: HashMap::from([(REAL_GPU, ADAPTER_WIDE_USED)]),
            ..GpuTick::default()
        };
        // Per-process values summing to a wildly different 5108 MB - the
        // shape of the original defect.
        for pid in 0..4u32 {
            tick.per_process.insert(
                pid,
                ProcessGpuUsage {
                    gpu_pct: None,
                    memory_bytes: Some(1_339_195_392),
                },
            );
        }

        let gpus = table.build(&tick);

        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].memory_used_bytes, Some(ADAPTER_WIDE_USED));
        let per_process_sum: u64 = tick
            .per_process
            .values()
            .filter_map(|usage| usage.memory_bytes)
            .sum();
        assert_ne!(gpus[0].memory_used_bytes, Some(per_process_sum));
    }

    /// Test 2. Used and total describe the same adapter-wide pool, so the
    /// gauge's numerator can never exceed its denominator.
    #[test]
    fn used_and_total_are_self_consistent() {
        let mut table = table_with_real_gpu();
        let tick = GpuTick {
            dedicated_used_bytes: HashMap::from([(REAL_GPU, ADAPTER_WIDE_USED)]),
            ..GpuTick::default()
        };

        let gpus = table.build(&tick);

        assert_eq!(gpus[0].memory_total_bytes, Some(VRAM_32GB));
        let used = gpus[0].memory_used_bytes.expect("used present");
        let total = gpus[0].memory_total_bytes.expect("total present");
        assert!(used <= total, "used {used} exceeded total {total}");
    }

    /// Test 2b. The total is no longer NVML-only, so it is present on an
    /// adapter no NVIDIA driver knows about.
    #[test]
    fn total_is_present_on_a_non_nvidia_adapter() {
        let mut table = AdapterTable::new();
        let mut amd = dxgi(REAL_GPU, "AMD Radeon RX 9070", Some(17_179_869_184), false);
        amd.vendor_id = 0x1002;
        amd.device_id = 0x7550;
        table.absorb_dxgi(&[amd]);

        // No NVML devices in the tick at all, so anything reported here can
        // only have come from DXGI.
        let tick = GpuTick {
            dedicated_used_bytes: HashMap::from([(REAL_GPU, ADAPTER_WIDE_USED)]),
            ..GpuTick::default()
        };
        assert!(tick.nvml.is_empty());

        let gpus = table.build(&tick);

        assert_eq!(gpus[0].memory_total_bytes, Some(17_179_869_184));
        assert_eq!(gpus[0].memory_used_bytes, Some(ADAPTER_WIDE_USED));
        assert_eq!(gpus[0].name, "AMD Radeon RX 9070");
    }

    /// Test 3. A failed GPU read is an adapter with unknown values, never an
    /// empty list - an empty list is the claim "this machine has no GPU".
    #[test]
    fn a_failed_tick_is_an_explicit_unknown_not_an_empty_list() {
        let table = table_with_real_gpu();

        let gpus = table.unknown();

        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 5090");
        assert_eq!(gpus[0].util_pct, None);
        assert_eq!(gpus[0].memory_used_bytes, None);
        assert_eq!(gpus[0].memory_total_bytes, None);
        assert_eq!(gpus[0].temperature_c, None);
    }

    /// Test 5. Slot 0 keeps meaning the same physical adapter when the other
    /// adapter drops out for a tick and comes back.
    #[test]
    fn adapter_slots_survive_an_adapter_dropping_out_and_returning() {
        let mut table = AdapterTable::new();
        table.absorb_dxgi(&[
            dxgi(REAL_GPU, "GPU A", Some(VRAM_32GB), false),
            dxgi(SECOND_GPU, "GPU B", Some(8_589_934_592), false),
        ]);

        let both = table.build(&GpuTick {
            util_pct: HashMap::from([(REAL_GPU, 10.0), (SECOND_GPU, 20.0)]),
            ..GpuTick::default()
        });
        // Only the second adapter reports: the first must keep slot 0 with
        // unknown values rather than the second sliding into it.
        let dropout = table.build(&GpuTick {
            util_pct: HashMap::from([(SECOND_GPU, 30.0)]),
            ..GpuTick::default()
        });
        let restored = table.build(&GpuTick {
            util_pct: HashMap::from([(REAL_GPU, 40.0), (SECOND_GPU, 50.0)]),
            ..GpuTick::default()
        });

        assert_eq!(
            both.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["GPU A", "GPU B"]
        );
        assert_eq!(
            dropout.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["GPU A", "GPU B"]
        );
        assert_eq!(dropout[0].util_pct, None);
        assert_eq!(dropout[1].util_pct, Some(30.0));
        assert_eq!(
            restored.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["GPU A", "GPU B"]
        );
        assert_eq!(restored[0].util_pct, Some(40.0));
        assert_eq!(restored[0].index, 0);
        assert_eq!(restored[1].index, 1);
    }

    /// Test 5b. Two adapters both reporting `phys_0` - the real shape of the
    /// reporting machine - must not collapse into one slot, and the software
    /// render driver must not take a slot next to the real card.
    #[test]
    fn software_adapters_never_occupy_a_slot() {
        let mut table = table_with_real_gpu();

        let gpus = table.build(&GpuTick {
            util_pct: HashMap::from([(REAL_GPU, 12.0), (BASIC_RENDER, 0.0)]),
            dedicated_used_bytes: HashMap::from([(REAL_GPU, ADAPTER_WIDE_USED), (BASIC_RENDER, 0)]),
            ..GpuTick::default()
        });

        assert_eq!(gpus.len(), 1);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 5090");
        assert_eq!(gpus[0].util_pct, Some(12.0));
        assert_eq!(gpus[0].memory_used_bytes, Some(ADAPTER_WIDE_USED));
    }

    /// Test 6. A negative counter reading is unknown, not zero.
    #[test]
    fn negative_counter_readings_are_unknown_not_zero() {
        assert_eq!(counter_bytes(-1.0), None);
        assert_eq!(counter_bytes(f64::NAN), None);
        assert_eq!(counter_bytes(0.0), Some(0));
        assert_eq!(counter_bytes(3_786_506_240.0), Some(3_786_506_240));
    }

    /// Test 6b. Task Manager sums concurrent same-engine-type instances
    /// before taking the max across engine types - the pre-fix flat max
    /// across every instance regardless of type picks only the busiest
    /// single contributor and under-reports whenever load is spread. Pinned
    /// against the real fixture: pids 4820 and 9100 both land an instance on
    /// the same adapter's `3D` engine, alongside each pid's own different
    /// second engine type.
    #[test]
    fn same_type_engine_instances_sum_before_the_cross_type_max() {
        use super::super::pdh::parse_instance_name;

        let fixture =
            include_str!("../../../tests/fixtures/resources/pdh_gpu_engine_instances.txt");
        let instances: Vec<(AdapterLuid, &str)> = fixture
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let instance = parse_instance_name(line).expect("instance name present");
                let luid = parse_gpu_luid(instance).expect("luid present");
                let engine_type = parse_gpu_engine_type(instance).expect("engine type present");
                (luid, engine_type)
            })
            .collect();
        assert_eq!(
            instances
                .iter()
                .map(|(luid, _)| *luid)
                .collect::<HashSet<_>>()
                .len(),
            1,
            "fixture's four instances all belong to one adapter"
        );

        // Fixture order: pid 4820 3D, pid 4820 VideoDecode, pid 9100 3D, pid
        // 9100 Copy - synthetic utilisation values chosen so the 3D bucket's
        // sum (55 + 60 = 115) both exceeds 100 (exercising the clamp) and
        // exceeds every other type's sum (exercising the cross-type max).
        let values = [55.0, 20.0, 60.0, 15.0];
        let readings: Vec<(AdapterLuid, &str, f64)> = instances
            .iter()
            .zip(values)
            .map(|(&(luid, engine_type), value)| (luid, engine_type, value))
            .collect();

        let result = aggregate_engine_util(readings);

        let luid = instances[0].0;
        // (a) + (c): the two pids' 3D readings sum (115) rather than max
        // (60), clamped to 100.
        // (b): the cross-type max still picks the largest type-sum, 100,
        // over VideoDecode's 20 and Copy's 15.
        assert_eq!(result.get(&luid), Some(&100.0));

        // The pre-fix flat max across every instance regardless of type
        // would have reported only the busiest single instance, 60 - the
        // under-report this fix closes.
        let flat_max = values.iter().copied().fold(0.0_f64, f64::max);
        assert_eq!(flat_max, 60.0);
        assert_ne!(result.get(&luid).copied(), Some(flat_max));
    }

    /// A non-NVIDIA adapter takes its temperature from the kernel perf data.
    #[test]
    fn kernel_temperature_fills_an_adapter_without_nvml() {
        let mut table = table_with_real_gpu();

        let gpus = table.build(&GpuTick {
            temperature_c: HashMap::from([(REAL_GPU, 52.3)]),
            ..GpuTick::default()
        });

        assert_eq!(gpus[0].temperature_c, Some(52.3));
    }

    /// NVML wins over the kernel reading when both exist, and an adapter with
    /// neither stays unknown.
    #[test]
    fn nvml_temperature_wins_over_the_kernel_reading() {
        let mut table = table_with_real_gpu();
        let nvml = NvmlDevice {
            pci_device_id: Some((0x2B85 << 16) | 0x10DE),
            stats: GpuStats {
                index: 0,
                name: "NVIDIA GeForce RTX 5090".to_string(),
                util_pct: None,
                memory_used_bytes: None,
                memory_total_bytes: None,
                temperature_c: Some(61.0),
            },
        };

        let both = table.build(&GpuTick {
            nvml: vec![nvml],
            temperature_c: HashMap::from([(REAL_GPU, 52.3)]),
            ..GpuTick::default()
        });
        let neither = table.build(&GpuTick::default());

        assert_eq!(both[0].temperature_c, Some(61.0));
        assert_eq!(neither[0].temperature_c, None);
    }

    /// NVML detail lands on the adapter with the matching PCI id rather than
    /// on whichever slot shares its index.
    #[test]
    fn nvml_detail_is_matched_by_pci_id_not_by_index() {
        let mut table = AdapterTable::new();
        let mut intel = dxgi(SECOND_GPU, "Intel Arc", Some(8_589_934_592), false);
        intel.vendor_id = 0x8086;
        intel.device_id = 0x56A0;
        // Intel enumerates first, so the NVIDIA card is slot 1 while NVML
        // knows it as device 0.
        table.absorb_dxgi(&[
            intel,
            dxgi(REAL_GPU, "NVIDIA GeForce RTX 5090", Some(VRAM_32GB), false),
        ]);

        let gpus = table.build(&GpuTick {
            nvml: vec![NvmlDevice {
                pci_device_id: Some((0x2B85 << 16) | 0x10DE),
                stats: GpuStats {
                    index: 0,
                    name: "NVIDIA GeForce RTX 5090".to_string(),
                    util_pct: Some(5.0),
                    memory_used_bytes: Some(1),
                    memory_total_bytes: Some(2),
                    temperature_c: Some(61.0),
                },
            }],
            ..GpuTick::default()
        });

        assert_eq!(gpus[0].temperature_c, None);
        assert_eq!(gpus[1].temperature_c, Some(61.0));
        // DXGI's capacity wins over NVML's.
        assert_eq!(gpus[1].memory_total_bytes, Some(VRAM_32GB));
    }

    /// Live cross-check against the machine's own reading. Needs a real GPU
    /// and the GPU PDH counter sets, so it is not part of the default run:
    ///
    /// ```text
    /// cargo test -p uplink-collectors --lib gpu::tests::live_probe -- --ignored --nocapture
    /// ```
    ///
    /// Compare the printed `used` against Task Manager's Performance > GPU >
    /// "Dedicated GPU memory" figure. They should agree to within the drift
    /// between the two samples.
    #[test]
    #[ignore = "requires a real GPU and the GPU PDH counter sets"]
    fn live_probe_matches_the_machines_own_dedicated_vram_reading() {
        let mut source = PdhGpuSource::open().expect("open PDH GPU source");
        // Utilization is a difference counter: the first collect only
        // establishes the baseline.
        let _ = source.sample().expect("first sample");
        std::thread::sleep(std::time::Duration::from_millis(1_000));
        let (gpus, per_process) = source.sample().expect("second sample");

        assert!(!gpus.is_empty(), "no adapters reported");
        let per_process_sum: u64 = per_process
            .values()
            .filter_map(|usage| usage.memory_bytes)
            .sum();
        for gpu in &gpus {
            println!(
                "[{}] {} util={:?}% used={:?} MB total={:?} MB temp={:?}C",
                gpu.index,
                gpu.name,
                gpu.util_pct,
                gpu.memory_used_bytes.map(|b| b / 1024 / 1024),
                gpu.memory_total_bytes.map(|b| b / 1024 / 1024),
                gpu.temperature_c
            );
        }
        println!(
            "per-process sum (the old, over-reporting figure) = {} MB",
            per_process_sum / 1024 / 1024
        );
        let used = gpus[0].memory_used_bytes.expect("adapter-wide used");
        let total = gpus[0].memory_total_bytes.expect("adapter-wide total");
        assert!(used <= total, "used {used} exceeded total {total}");
        assert!(
            !per_process.is_empty(),
            "per-process usage must still populate for the process table"
        );
    }
}
