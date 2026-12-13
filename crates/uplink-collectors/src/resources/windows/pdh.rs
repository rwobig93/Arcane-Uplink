//! Thin PDH (Performance Data Helper) query wrapper.
//!
//! Real PDH sessions (`PdhOpenQueryW`/`PdhAddEnglishCounterW`/`PdhCollectQueryData`)
//! are only reachable through [`PdhQuery`], used by the sampling loop in
//! [`super::sampler`]. The pure string-parsing helpers below - counter
//! instance-name extraction and `pid_<PID>` parsing - have no dependency on a
//! live PDH session, so they run as ordinary unit tests against recorded
//! instance-name fixtures (see `tests/fixtures/resources/pdh_instances.txt`),
//! per the plan's success criteria.
//!
//! WMI is 5-50x slower than PDH in a poll loop and is never used here, even
//! for GPU metrics (`\GPU Engine(*)`, `\GPU Process Memory(*)`).

use std::collections::HashMap;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PDH_CALC_NEGATIVE_DENOMINATOR,
    PDH_CALC_NEGATIVE_TIMEBASE, PDH_CALC_NEGATIVE_VALUE, PDH_CSTATUS_INVALID_DATA,
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_NO_COUNTER, PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_NO_OBJECT,
    PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_INVALID_DATA, PDH_MORE_DATA, PDH_NO_DATA,
};

use super::dxgi::AdapterLuid;
use crate::error::SourceError;

/// GPU Engine utilization, one instance per (pid, luid, phys adapter, engine
/// type) - read through a [`WildcardCounter`].
pub const GPU_ENGINE_UTIL_PATH: &str = r"\GPU Engine(*)\Utilization Percentage";
/// Per-process dedicated GPU memory usage. One instance per (pid, luid,
/// phys adapter). This is the counter the process table wants; it is NOT a
/// system total - see [`GPU_ADAPTER_MEMORY_PATH`].
pub const GPU_PROCESS_MEMORY_PATH: &str = r"\GPU Process Memory(*)\Dedicated Usage";
/// Adapter-wide dedicated VRAM in use, one instance per
/// (luid, phys adapter) - what Task Manager shows as "Dedicated GPU memory".
///
/// This is deliberately a different counter set from
/// [`GPU_PROCESS_MEMORY_PATH`], not a different formatting of it. Summing the
/// per-process counter across processes double-counts shared allocations and
/// inherits its documented failure to settle back down after a process frees
/// GPU resources (KB4490156). Measured on an RTX 5090 in the same tick: the
/// per-process sum read 4954 MB against this counter's 3489 MB.
pub const GPU_ADAPTER_MEMORY_PATH: &str = r"\GPU Adapter Memory(*)\Dedicated Usage";

// `sampler::WindowsResourceSampler` sources disk/network rates from sysinfo
// (`Disk::usage()`/`NetworkData` cumulative counters through
// `common::CounterRates`, the same mechanism the Linux sampler uses),
// which keeps disk-letter/adapter identity consistent across OSes and
// avoids correlating sysinfo's disk/adapter names against PDH's
// `PhysicalDisk`/`Network Interface` instance names (e.g. `0 C:` vs `C:`),
// which have no documented 1:1 mapping. These paths and `WildcardCounter`
// are kept ready for a follow-up that wires a PDH-backed disk/network source
// the same way `gpu.rs` does for `\GPU Engine(*)`/`\GPU Process Memory(*)`,
// which sysinfo cannot see at all.
#[allow(dead_code)]
pub const PHYSICAL_DISK_READ_PATH: &str = r"\PhysicalDisk(*)\Disk Read Bytes/sec";
#[allow(dead_code)]
pub const PHYSICAL_DISK_WRITE_PATH: &str = r"\PhysicalDisk(*)\Disk Write Bytes/sec";
#[allow(dead_code)]
pub const NETWORK_RX_PATH: &str = r"\Network Interface(*)\Bytes Received/sec";
#[allow(dead_code)]
pub const NETWORK_TX_PATH: &str = r"\Network Interface(*)\Bytes Sent/sec";

/// Per-logical-disk idle time, one instance per drive letter (`C:`), per
/// mount-less volume (`HarddiskVolume3`), plus a `_Total` aggregate -
/// read through a [`WildcardCounter`].
///
/// Busy percent is derived as `100 - idle` (see [`compute_disk_busy_pct`])
/// rather than read straight from `% Disk Time`. `% Disk Time` is
/// `Avg. Disk Queue Length x 100`, so it exceeds 100% whenever more than one
/// I/O is outstanding - routine on multi-queue/NVMe devices - which makes it
/// unusable as a 0-100 utilisation figure without inventing an
/// interpretation for the overshoot. `% Idle Time` is a straight timer: the
/// share of the interval the device had nothing in flight.
///
/// `LogicalDisk`, not `PhysicalDisk`, because `DiskStats` entries are
/// volumes (one per mount point, from sysinfo) - see
/// [`logical_disk_instance`] for how the two are correlated.
pub const LOGICAL_DISK_IDLE_PATH: &str = r"\LogicalDisk(*)\% Idle Time";

/// System-wide CPU frequency scaling, single `_Total` instance (no wildcard).
/// Task Manager's own "Speed" figure is this counter x the nominal clock, not
/// sysinfo's `Cpu::frequency()` (`CallNtPowerInformation(ProcessorInformation)`
/// -> `PROCESSOR_POWER_INFORMATION.CurrentMhz`), which is documented to report
/// a static/near-base value and does not track Turbo Boost - see
/// [`super::sampler`] for the flat-line symptom this fixes.
pub const CPU_PROCESSOR_PERFORMANCE_PATH: &str =
    r"\Processor Information(_Total)\% Processor Performance";

/// Registry path (relative to `HKEY_LOCAL_MACHINE`) of the nominal/base CPU
/// clock - the same value Windows itself derives its own base-clock figure
/// from. Read once at [`PdhCpuFrequencySource::open`], never per tick.
const CPU_BASE_CLOCK_KEY: &str = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
const CPU_BASE_CLOCK_VALUE: &str = "~MHz";

fn check(status: u32) -> Result<(), SourceError> {
    if status == ERROR_SUCCESS.0 {
        Ok(())
    } else {
        Err(SourceError::Unavailable(format!(
            "PDH call failed: 0x{status:08X}"
        )))
    }
}

/// PDH statuses that mean "this counter has nothing to report right now",
/// not "the query is broken".
///
/// These are per-counter conditions and routine on the GPU counter sets: a
/// difference counter such as `Utilization Percentage` has no value until its
/// second collect, and an instance can vanish between the wildcard resync and
/// the read when a GPU process exits. Treating any of them as a hard error
/// fails the whole tick over one counter - which is exactly how the GPU
/// widget came to blank intermittently. Measured on a live machine: the very
/// first `sample()` returned `PDH_INVALID_DATA` every time.
const NO_DATA_YET: [u32; 9] = [
    PDH_INVALID_DATA,
    PDH_CSTATUS_INVALID_DATA,
    PDH_CSTATUS_NO_INSTANCE,
    PDH_CSTATUS_NO_OBJECT,
    PDH_CSTATUS_NO_COUNTER,
    PDH_NO_DATA,
    PDH_CALC_NEGATIVE_DENOMINATOR,
    PDH_CALC_NEGATIVE_TIMEBASE,
    PDH_CALC_NEGATIVE_VALUE,
];

fn is_no_data_yet(status: u32) -> bool {
    NO_DATA_YET.contains(&status)
}

/// One open PDH query. Never call into this from anywhere but the sampler's
/// blocking sample loop - PDH sessions are not free to open/close per tick.
pub struct PdhQuery {
    handle: PDH_HQUERY,
}

// PDH handles are plain opaque pointers owned by this struct; the sampler
// only ever touches them from the single blocking-task thread that owns it.
unsafe impl Send for PdhQuery {}

impl PdhQuery {
    pub fn open() -> Result<Self, SourceError> {
        let mut handle = PDH_HQUERY::default();
        check(unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut handle) })?;
        Ok(Self { handle })
    }

    /// Adds one counter by its English path, which PDH resolves on every Windows display
    /// language (`PdhAddCounterW` would need the localised path). A failure is logged once
    /// here, with the path and PDH status, because the caller degrades to "no reading" and
    /// nothing else would say why.
    pub fn add_counter(&mut self, path: &str) -> Result<PDH_HCOUNTER, SourceError> {
        let wide = HSTRING::from(path);
        let mut counter = PDH_HCOUNTER::default();
        let status = unsafe { PdhAddEnglishCounterW(self.handle, &wide, 0, &mut counter) };
        if status != ERROR_SUCCESS.0 {
            tracing::warn!(
                path,
                status = format!("0x{status:08X}"),
                "PDH counter could not be opened; its readings stay unavailable"
            );
            return Err(SourceError::Unavailable(format!(
                "PDH counter {path} could not be opened: 0x{status:08X}"
            )));
        }
        Ok(counter)
    }

    /// Adds a wildcard path such as [`GPU_ENGINE_UTIL_PATH`] as one multi-instance counter.
    /// PDH re-expands it on every collect, so instances that appear or vanish need no
    /// bookkeeping here.
    pub fn add_wildcard(&mut self, path: &str) -> Result<WildcardCounter, SourceError> {
        Ok(WildcardCounter {
            handle: self.add_counter(path)?,
            buffer: Vec::new(),
        })
    }

    /// A query with no counters yet (GPU counter sets absent or disabled)
    /// reports `PDH_NO_DATA`; that is an empty tick, not a broken session.
    pub fn collect(&self) -> Result<(), SourceError> {
        let status = unsafe { PdhCollectQueryData(self.handle) };
        if is_no_data_yet(status) {
            return Ok(());
        }
        check(status)
    }

    /// `Ok(None)` means the counter has no valid data yet (e.g. it was just
    /// added and difference-style counters such as `Utilization Percentage`
    /// need a second [`Self::collect`] before they report a real value, or
    /// the instance went away mid-tick) - this is expected, not an error, and
    /// must not take the rest of the tick's counters down with it. See
    /// [`NO_DATA_YET`].
    pub fn formatted_value(counter: PDH_HCOUNTER) -> Result<Option<f64>, SourceError> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        let status =
            unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut value) };
        if is_no_data_yet(status) {
            return Ok(None);
        }
        check(status)?;
        if value.CStatus != 0 {
            return Ok(None);
        }
        Ok(Some(unsafe { value.Anonymous.doubleValue }))
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        let _ = unsafe { PdhCloseQuery(self.handle) };
    }
}

/// A multi-instance counter (`(*)` in its path) read as `(instance name, value)` pairs.
///
/// One counter handle covers every instance PDH currently knows, so there is no per-instance
/// counter to add or drop. Instance names (`C:`, `_Total`, `luid_0x..._phys_0`) are not
/// localised.
pub struct WildcardCounter {
    handle: PDH_HCOUNTER,
    /// Receives the item array and the names it points at; 8-byte aligned for the items. Kept
    /// between reads so the steady state does not allocate.
    buffer: Vec<u64>,
}

// The handle is an opaque pointer owned by the query that created it, which only the sampler's
// blocking thread touches (see `PdhQuery`).
unsafe impl Send for WildcardCounter {}

impl WildcardCounter {
    /// Instances with a valid value from the last [`PdhQuery::collect`]. Instances with no
    /// value yet (a difference counter's first collect, an instance that appeared mid-window)
    /// are skipped, and so is a counter with nothing to report - never an error.
    pub fn read(&mut self) -> Result<Vec<(String, f64)>, SourceError> {
        // The instance set can grow between the size probe and the read, so retry a few times.
        for _ in 0..4 {
            let mut bytes = (self.buffer.len() * size_of::<u64>()) as u32;
            let mut count = 0u32;
            let items = (!self.buffer.is_empty()).then(|| {
                self.buffer
                    .as_mut_ptr()
                    .cast::<PDH_FMT_COUNTERVALUE_ITEM_W>()
            });
            let status = unsafe {
                PdhGetFormattedCounterArrayW(
                    self.handle,
                    PDH_FMT_DOUBLE,
                    &mut bytes,
                    &mut count,
                    items,
                )
            };
            if status == PDH_MORE_DATA {
                self.buffer
                    .resize((bytes as usize).div_ceil(size_of::<u64>()), 0);
                continue;
            }
            if is_no_data_yet(status) {
                return Ok(Vec::new());
            }
            check(status)?;
            let Some(items) = items.filter(|_| count > 0) else {
                return Ok(Vec::new());
            };
            // SAFETY: PDH filled `count` items at the start of `buffer`, and each item's name
            // points at a terminated string inside that same buffer.
            let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
            return Ok(unsafe { decode_counter_items(items) });
        }
        Ok(Vec::new())
    }
}

/// Reads `counter`, or nothing when it could not be added.
pub fn read_wildcard(
    counter: &mut Option<WildcardCounter>,
) -> Result<Vec<(String, f64)>, SourceError> {
    counter
        .as_mut()
        .map_or(Ok(Vec::new()), WildcardCounter::read)
}

/// The `(instance name, value)` pairs of the items whose status says the value is valid.
///
/// # Safety
/// Every item's `szName` must point at a null-terminated UTF-16 string that stays valid for
/// the call.
unsafe fn decode_counter_items(items: &[PDH_FMT_COUNTERVALUE_ITEM_W]) -> Vec<(String, f64)> {
    items
        .iter()
        .filter(|item| {
            matches!(
                item.FmtValue.CStatus,
                PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
            )
        })
        .filter_map(|item| {
            let name = unsafe { item.szName.to_string() }.ok()?;
            Some((name, unsafe { item.FmtValue.Anonymous.doubleValue }))
        })
        .collect()
}

/// Extracts the instance name from a full PDH counter path, e.g.
/// `\GPU Engine(pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D)\Utilization Percentage`
/// -> `pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D`.
#[cfg(test)]
pub fn parse_instance_name(counter_path: &str) -> Option<&str> {
    let start = counter_path.find('(')? + 1;
    let end = counter_path.rfind(')')?;
    (end > start).then(|| &counter_path[start..end])
}

/// Extracts the PID from a `GPU Engine`/`GPU Process Memory` instance name,
/// e.g. `pid_4820_luid_0x00000000_0x0000c6c7_phys_0_eng_0_engtype_3d` -> `4820`.
pub fn parse_gpu_instance_pid(instance: &str) -> Option<u32> {
    let rest = instance.strip_prefix("pid_")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

/// Extracts the GPU engine type suffix, e.g. `..._engtype_3D` -> `"3D"`.
pub fn parse_gpu_engine_type(instance: &str) -> Option<&str> {
    instance.rsplit_once("_engtype_").map(|(_, kind)| kind)
}

/// Extracts the adapter LUID from a GPU counter instance name, e.g.
/// `pid_4820_luid_0x00000000_0x0000c6c7_phys_0_eng_0_engtype_3d` or
/// `luid_0x00000000_0x00010ca6_phys_0` -> `AdapterLuid { high: 0, low: 0xc6c7 }`.
///
/// The LUID, not the `phys_N` suffix, is the adapter's identity: every
/// adapter on a typical machine reports `phys_0`, so keying on `phys` alone
/// silently merges distinct adapters (observed: an RTX 5090 and the Microsoft
/// Basic Render Driver both landing in slot 0).
pub fn parse_gpu_luid(instance: &str) -> Option<AdapterLuid> {
    let (_, after) = instance.split_once("luid_0x")?;
    let (high, rest) = after.split_once("_0x")?;
    let low: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
    let high = u32::from_str_radix(high, 16).ok()? as i32;
    let low = u32::from_str_radix(&low, 16).ok()?;
    Some(AdapterLuid::new(high, low))
}

/// One-time nominal/base CPU clock in MHz, from [`CPU_BASE_CLOCK_KEY`]. This
/// is the same value Windows itself derives its own base-clock figure from.
/// `None` when unavailable (locked-down registry access, exotic CPU vendor) -
/// callers fall back to sysinfo's static reading (Decision 5 of the plan
/// item that introduced this source).
pub fn read_base_clock_mhz() -> Option<u64> {
    let key = windows_registry::LOCAL_MACHINE
        .open(CPU_BASE_CLOCK_KEY)
        .ok()?;
    let mhz = key.get_u32(CPU_BASE_CLOCK_VALUE).ok()?;
    (mhz > 0).then_some(mhz as u64)
}

/// `nominal_mhz * (pct_processor_performance / 100.0)`, rounded to the
/// nearest MHz. Deliberately NOT clamped to `nominal_mhz` - `% Processor
/// Performance` legitimately exceeds 100% under Turbo Boost, so the derived
/// value legitimately exceeds the nominal clock. A negative or non-finite
/// reading (the counter gave us something uninterpretable) is unknown, not
/// zero - same "unknown, not zero" discipline the GPU byte-counter reader
/// follows for negative counter values.
pub fn compute_frequency_mhz(nominal_mhz: u64, pct_processor_performance: f64) -> Option<u64> {
    if !pct_processor_performance.is_finite() || pct_processor_performance < 0.0 {
        return None;
    }
    let mhz = nominal_mhz as f64 * (pct_processor_performance / 100.0);
    (mhz.is_finite() && mhz >= 0.0).then_some(mhz.round() as u64)
}

/// `% Idle Time` -> disk busy percent.
///
/// Clamped to 0-100: the counter is a timer sampled against an interval, so
/// at interval boundaries it can read marginally outside its nominal range,
/// and a reading above 100 would otherwise turn into a negative busy figure.
/// A non-finite reading is uninterpretable, which is unknown - never zero,
/// same discipline as [`compute_frequency_mhz`].
pub fn compute_disk_busy_pct(idle_pct: f64) -> Option<f64> {
    idle_pct
        .is_finite()
        .then(|| (100.0 - idle_pct).clamp(0.0, 100.0))
}

/// Canonical PDH `LogicalDisk` instance key for a drive, from either side of
/// the correlation: a PDH instance name (`C:`, `c:`) or a sysinfo
/// `DiskStats::mount_point` (`C:\`).
///
/// Correlation is on the MOUNT POINT, not on `DiskStats::name`: sysinfo's
/// Windows `Disk::name()` is the volume *label* from `GetVolumeInformationW`
/// (whatever the user called the drive, and empty on an unlabelled volume),
/// so it cannot identify a `LogicalDisk` instance and is not even unique
/// across disks. `mount_point` is the drive root, which is exactly the form
/// PDH names its drive instances with.
///
/// `None` for anything that is not a drive-letter root, which deliberately
/// drops both the `_Total` aggregate (an average across volumes, not a disk)
/// and directory mount points such as `C:\mounts\data\` (whose volume
/// appears to PDH as `HarddiskVolumeN`, with no way to tie it back to the
/// path). Those disks report unknown rather than borrowing another drive's
/// number.
pub fn logical_disk_instance(drive_or_mount_point: &str) -> Option<String> {
    let trimmed = drive_or_mount_point.trim_end_matches(['\\', '/']);
    let mut chars = trimmed.chars();
    let letter = chars.next()?;
    (letter.is_ascii_alphabetic() && chars.as_str() == ":")
        .then(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// The disk-busy half of a tick, as
/// [`super::sampler::WindowsResourceSampler`] sees it.
///
/// A trait for the same reason as [`CpuFrequencySource`]: the sampler's
/// instance-to-disk correlation and its "unknown, not zero" fallback are
/// reachable from a test without a live PDH session.
pub trait DiskBusySource: Send {
    /// Busy percent (0-100) keyed by [`logical_disk_instance`]. A drive
    /// absent from the map is unknown for this tick, never zero: `% Idle
    /// Time` reports nothing until its second [`PdhQuery::collect`], and a
    /// virtualised or network-backed volume may never populate it at all.
    fn sample(&mut self) -> Result<HashMap<String, f64>, SourceError>;
}

/// PDH-backed disk busy percent from [`LOGICAL_DISK_IDLE_PATH`]. Own query,
/// mirroring [`super::gpu::PdhGpuSource`]'s shape.
pub struct PdhDiskBusySource {
    query: PdhQuery,
    idle: WildcardCounter,
}

// Counter handles and query are opaque pointers owned exclusively by this
// struct and only ever touched from the single blocking-task thread driving
// the sampler, same reasoning as `PdhQuery`/`PdhGpuSource`.
unsafe impl Send for PdhDiskBusySource {}

impl PdhDiskBusySource {
    pub fn open() -> Result<Self, SourceError> {
        let mut query = PdhQuery::open()?;
        let idle = query.add_wildcard(LOGICAL_DISK_IDLE_PATH)?;
        Ok(Self { query, idle })
    }
}

impl DiskBusySource for PdhDiskBusySource {
    fn sample(&mut self) -> Result<HashMap<String, f64>, SourceError> {
        self.query.collect()?;
        let idle = self.idle.read()?;
        let mut busy = HashMap::with_capacity(idle.len());
        for (instance, idle_pct) in idle {
            // Drops `_Total` and mount-less `HarddiskVolumeN` instances.
            let Some(key) = logical_disk_instance(&instance) else {
                continue;
            };
            if let Some(pct) = compute_disk_busy_pct(idle_pct) {
                busy.insert(key, pct);
            }
        }
        Ok(busy)
    }
}

/// The CPU-frequency half of a tick, as
/// [`super::sampler::WindowsResourceSampler`] sees it.
///
/// A trait purely so the sampler's fallback path (a failed PDH/registry read
/// yields the existing sysinfo value, never `0`/`None`) is reachable from a
/// test without a live PDH session - same reasoning as [`super::gpu::GpuSource`].
pub trait CpuFrequencySource: Send {
    /// `Ok(None)` covers both `NO_DATA_YET` (the counter is a ratio counter
    /// and needs a second [`PdhQuery::collect`] before its first tick) and
    /// any other "nothing usable this tick" case - the sampler treats both
    /// identically: fall back to sysinfo's `Cpu::frequency()` for that tick.
    fn sample(&mut self) -> Result<Option<u64>, SourceError>;
}

/// PDH-backed CPU frequency: [`CPU_PROCESSOR_PERFORMANCE_PATH`] x the nominal
/// clock read once from the registry. Own query lifecycle, mirroring
/// [`super::gpu::PdhGpuSource`]'s shape - a single, non-wildcard counter.
pub struct PdhCpuFrequencySource {
    query: PdhQuery,
    counter: PDH_HCOUNTER,
    nominal_mhz: u64,
}

// Counter handle and query are opaque pointers owned exclusively by this
// struct and only ever touched from the single blocking-task thread driving
// the sampler, same reasoning as `PdhQuery`/`PdhGpuSource`.
unsafe impl Send for PdhCpuFrequencySource {}

impl PdhCpuFrequencySource {
    /// A missing/unreadable base clock is treated the same as a failed
    /// counter add: the whole source fails to open, and the sampler falls
    /// back to sysinfo for every tick rather than reporting a frequency
    /// derived from a guessed nominal clock.
    pub fn open() -> Result<Self, SourceError> {
        let nominal_mhz = read_base_clock_mhz().ok_or_else(|| {
            SourceError::Unavailable("CPU base clock registry value unavailable".into())
        })?;
        let mut query = PdhQuery::open()?;
        let counter = query.add_counter(CPU_PROCESSOR_PERFORMANCE_PATH)?;
        Ok(Self {
            query,
            counter,
            nominal_mhz,
        })
    }
}

impl CpuFrequencySource for PdhCpuFrequencySource {
    fn sample(&mut self) -> Result<Option<u64>, SourceError> {
        self.query.collect()?;
        let Some(pct) = PdhQuery::formatted_value(self.counter)? else {
            return Ok(None);
        };
        Ok(compute_frequency_mhz(self.nominal_mhz, pct))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_INSTANCE: &str = "pid_4820_luid_0x00000000_0x0000c6c7_phys_0_eng_0_engtype_3D";

    #[test]
    fn parses_instance_name_out_of_full_counter_path() {
        let path = format!(r"\GPU Engine({SAMPLE_INSTANCE})\Utilization Percentage");
        assert_eq!(parse_instance_name(&path), Some(SAMPLE_INSTANCE));
    }

    #[test]
    fn returns_none_for_paths_without_parentheses() {
        assert_eq!(
            parse_instance_name(r"\Processor(_Total)\% Processor Time"),
            Some("_Total")
        );
        assert_eq!(parse_instance_name(r"\System\Processes"), None);
    }

    #[test]
    fn extracts_pid_from_gpu_instance_name() {
        assert_eq!(parse_gpu_instance_pid(SAMPLE_INSTANCE), Some(4820));
        assert_eq!(
            parse_gpu_instance_pid("pid_1_luid_0x0_0x0_phys_0_eng_1_engtype_VideoDecode"),
            Some(1)
        );
    }

    #[test]
    fn non_pid_instances_yield_none() {
        assert_eq!(parse_gpu_instance_pid("_Total"), None);
        assert_eq!(parse_gpu_instance_pid("pid_abc_luid_x"), None);
    }

    #[test]
    fn extracts_engine_type_suffix() {
        assert_eq!(parse_gpu_engine_type(SAMPLE_INSTANCE), Some("3D"));
        assert_eq!(
            parse_gpu_engine_type("pid_1_luid_0x0_0x0_phys_0_eng_1_engtype_VideoDecode"),
            Some("VideoDecode")
        );
        assert_eq!(parse_gpu_engine_type("_Total"), None);
    }

    #[test]
    fn extracts_adapter_luid_from_engine_and_adapter_memory_instances() {
        assert_eq!(
            parse_gpu_luid(SAMPLE_INSTANCE),
            Some(AdapterLuid::new(0, 0xc6c7))
        );
        assert_eq!(
            parse_gpu_luid("luid_0x00000000_0x00010ca6_phys_0"),
            Some(AdapterLuid::new(0, 0x0001_0ca6))
        );
        assert_eq!(
            parse_gpu_luid("luid_0x00000001_0x0001479c_phys_0_part_0"),
            Some(AdapterLuid::new(1, 0x0001_479c))
        );
        assert_eq!(parse_gpu_luid("_Total"), None);
        assert_eq!(parse_gpu_luid("pid_1_luid_0xzz_0x1_phys_0"), None);
    }

    /// The regression that made `gpus[0]` ambiguous: every adapter on a
    /// typical machine reports `phys_0`, so two distinct adapters must be
    /// told apart by LUID alone.
    #[test]
    fn two_adapters_sharing_phys_0_parse_to_distinct_luids() {
        let fixture =
            include_str!("../../../tests/fixtures/resources/pdh_gpu_adapter_memory_instances.txt");
        let luids: Vec<AdapterLuid> = fixture
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|line| {
                let instance = parse_instance_name(line).expect("instance name present");
                parse_gpu_luid(instance).expect("luid present")
            })
            .collect();
        assert_eq!(
            luids,
            vec![
                AdapterLuid::new(0, 0x0001_0ca6),
                AdapterLuid::new(0, 0x0001_479c),
            ]
        );
    }

    #[test]
    fn wildcard_instance_fixture_lines_all_parse() {
        let fixture =
            include_str!("../../../tests/fixtures/resources/pdh_gpu_engine_instances.txt");
        let mut pids = Vec::new();
        for line in fixture.lines().filter(|l| !l.trim().is_empty()) {
            let instance = parse_instance_name(line).expect("instance name present");
            if let Some(pid) = parse_gpu_instance_pid(instance) {
                pids.push(pid);
            }
        }
        assert_eq!(pids, vec![4820, 4820, 9100, 9100]);
    }

    /// Decision 1: busy is `100 - idle`, and the derived figure stays inside
    /// the 0-100 scale a percentage promises even when the timer overshoots
    /// its nominal range at an interval boundary.
    #[test]
    fn disk_busy_is_the_complement_of_idle_time_within_zero_to_one_hundred() {
        assert_eq!(compute_disk_busy_pct(100.0), Some(0.0));
        assert_eq!(compute_disk_busy_pct(72.5), Some(27.5));
        assert_eq!(compute_disk_busy_pct(0.0), Some(100.0));
        // Overshoot in both directions saturates rather than producing a
        // negative busy figure or one above 100.
        assert_eq!(compute_disk_busy_pct(104.0), Some(0.0));
        assert_eq!(compute_disk_busy_pct(-3.0), Some(100.0));
    }

    /// An uninterpretable reading is unknown, never zero - a `0` here would
    /// render as a genuinely idle disk.
    #[test]
    fn non_finite_idle_readings_are_unknown_not_zero() {
        assert_eq!(compute_disk_busy_pct(f64::NAN), None);
        assert_eq!(compute_disk_busy_pct(f64::INFINITY), None);
    }

    /// The correlation this item deliberately reintroduces, scoped to
    /// busy-percent only: a PDH `LogicalDisk` instance and a sysinfo
    /// `DiskStats::mount_point` must reduce to the same key.
    #[test]
    fn pdh_instances_and_sysinfo_mount_points_reduce_to_the_same_key() {
        let from_pdh = logical_disk_instance("C:").expect("pdh instance");
        let from_sysinfo = logical_disk_instance(r"C:\").expect("mount point");

        assert_eq!(from_pdh, "C:");
        assert_eq!(from_pdh, from_sysinfo);
        assert_eq!(logical_disk_instance("d:"), Some("D:".into()));
    }

    /// Everything that is not a drive-letter root is dropped rather than
    /// guessed at: `_Total` is an average across volumes, and a directory
    /// mount point's volume is named `HarddiskVolumeN` by PDH with no way
    /// back to the path. Both must report unknown, not another drive's load.
    #[test]
    fn non_drive_letter_instances_are_dropped_rather_than_guessed() {
        assert_eq!(logical_disk_instance("_Total"), None);
        assert_eq!(logical_disk_instance("HarddiskVolume3"), None);
        assert_eq!(logical_disk_instance(r"C:\mounts\data\"), None);
        assert_eq!(logical_disk_instance(r"\\server\share"), None);
        assert_eq!(logical_disk_instance(""), None);
    }

    /// Live proof against the real `\LogicalDisk(*)\% Idle Time` counter set
    /// on the running machine - the half a fixture cannot cover, since PDH's
    /// instance naming is exactly what this item had to assume.
    ///
    /// `#[ignore]`d by default: it needs a real PDH session and two collects
    /// a tick apart, which is not something the unit-test suite should pay
    /// for. Run it deliberately with
    /// `cargo test -p uplink-collectors --lib -- --ignored disk_busy`
    /// when validating on a new machine or a virtualised disk (where
    /// `% Idle Time` may never populate - in which case the correct result
    /// is an empty map, not a fabricated number, which is what this asserts).
    #[test]
    #[ignore = "opens a live PDH session and sleeps a tick; run with --ignored"]
    fn live_pdh_disk_busy_reports_drive_letters_within_range() {
        let mut source = PdhDiskBusySource::open().expect("PDH query");

        // `% Idle Time` is a timer counter: the first collect only
        // establishes a baseline, so this must report nothing at all.
        let first = source.sample().expect("first sample");
        assert!(first.is_empty(), "{first:?} before a second collect");

        std::thread::sleep(std::time::Duration::from_millis(500));
        let second = source.sample().expect("second sample");

        for (instance, pct) in &second {
            assert_eq!(
                logical_disk_instance(instance).as_deref(),
                Some(instance.as_str()),
                "instance keys are already canonical"
            );
            assert!((0.0..=100.0).contains(pct), "{instance} -> {pct}");
        }
        eprintln!("live LogicalDisk busy percent: {second:?}");
    }

    /// The regression this whole item exists to fix: sysinfo's Windows
    /// `Cpu::frequency()` is a near-static reading, so the history graph was
    /// a flat line. Feeding varying `% Processor Performance` readings
    /// through the pure arithmetic - the same shape a live PDH session would
    /// hand the sampler tick to tick - must NOT collapse to one value.
    #[test]
    fn frequency_varies_with_processor_performance_across_ticks() {
        let nominal_mhz = 3_600;
        let idle = compute_frequency_mhz(nominal_mhz, 42.0);
        let turbo = compute_frequency_mhz(nominal_mhz, 138.0);

        assert_eq!(idle, Some(1_512));
        assert_eq!(turbo, Some(4_968));
        assert_ne!(idle, turbo, "frequency must not be constant across ticks");
    }

    /// Decision 2: `% Processor Performance` legitimately exceeds 100% under
    /// Turbo Boost, so the derived MHz must be allowed to exceed the nominal
    /// clock - clamping would silently reintroduce the flat-line-at-base
    /// symptom this item exists to fix.
    #[test]
    fn turbo_boost_readings_are_not_clamped_to_the_nominal_clock() {
        let nominal_mhz = 3_600;
        let turbo = compute_frequency_mhz(nominal_mhz, 150.0).expect("value present");
        assert!(turbo > nominal_mhz, "{turbo} did not exceed {nominal_mhz}");
    }

    /// A negative or non-finite counter reading is unknown, never zero.
    #[test]
    fn invalid_processor_performance_readings_are_unknown_not_zero() {
        assert_eq!(compute_frequency_mhz(3_600, -1.0), None);
        assert_eq!(compute_frequency_mhz(3_600, f64::NAN), None);
        assert_eq!(compute_frequency_mhz(3_600, f64::INFINITY), None);
        assert_eq!(compute_frequency_mhz(3_600, 0.0), Some(0));
    }

    /// Builds the item array PDH hands back: items first, names after, every `szName` pointing
    /// into `names`.
    fn items_for(
        entries: &[(&str, u32, f64)],
        names: &mut Vec<u16>,
    ) -> Vec<PDH_FMT_COUNTERVALUE_ITEM_W> {
        use windows::core::PWSTR;
        use windows::Win32::System::Performance::PDH_FMT_COUNTERVALUE_0;
        let mut offsets = Vec::new();
        for (name, _, _) in entries {
            offsets.push(names.len());
            names.extend(name.encode_utf16());
            names.push(0);
        }
        entries
            .iter()
            .zip(offsets)
            .map(|((_, status, value), offset)| PDH_FMT_COUNTERVALUE_ITEM_W {
                szName: PWSTR(unsafe { names.as_mut_ptr().add(offset) }),
                FmtValue: PDH_FMT_COUNTERVALUE {
                    CStatus: *status,
                    Anonymous: PDH_FMT_COUNTERVALUE_0 {
                        doubleValue: *value,
                    },
                },
            })
            .collect()
    }

    #[test]
    fn counter_items_decode_to_names_and_values_skipping_invalid_statuses() {
        let mut names = Vec::new();
        let items = items_for(
            &[
                ("C:", PDH_CSTATUS_VALID_DATA, 91.5),
                ("D:", PDH_CSTATUS_INVALID_DATA, 0.0),
                ("_Total", PDH_CSTATUS_NEW_DATA, 95.0),
                ("E:", PDH_CALC_NEGATIVE_VALUE, 1.0),
            ],
            &mut names,
        );
        let decoded = unsafe { decode_counter_items(&items) };
        assert_eq!(
            decoded,
            vec![("C:".to_string(), 91.5), ("_Total".to_string(), 95.0)]
        );
    }

    /// Every path constant opens through the English-name API, which is what keeps them working
    /// on a non-English Windows.
    #[test]
    fn every_path_constant_opens_through_the_english_counter_api() {
        let mut query = PdhQuery::open().expect("PDH query opens");
        for path in [
            GPU_ENGINE_UTIL_PATH,
            GPU_PROCESS_MEMORY_PATH,
            GPU_ADAPTER_MEMORY_PATH,
            LOGICAL_DISK_IDLE_PATH,
            CPU_PROCESSOR_PERFORMANCE_PATH,
            super::super::thermal_zone::THERMAL_ZONE_PATH,
            super::super::thermal_zone::THERMAL_ZONE_HIGH_PRECISION_PATH,
        ] {
            query
                .add_counter(path)
                .unwrap_or_else(|err| panic!("{path}: {err}"));
        }
    }

    #[test]
    fn a_counter_path_naming_an_unknown_object_is_refused() {
        let mut query = PdhQuery::open().expect("PDH query opens");
        let result = query.add_counter(r"\Uplink Nonexistent Counter Object 20260928(*)\Nope");
        assert!(result.is_err(), "{result:?}");
    }

    /// `_Total` is the one `LogicalDisk` instance every Windows has, whatever its language.
    #[test]
    fn the_logical_disk_wildcard_reports_the_total_instance() {
        let mut query = PdhQuery::open().expect("PDH query opens");
        let mut idle = query
            .add_wildcard(LOGICAL_DISK_IDLE_PATH)
            .expect("wildcard counter");
        query.collect().expect("first collect");
        std::thread::sleep(std::time::Duration::from_millis(300));
        query.collect().expect("second collect");
        let instances = idle.read().expect("read");
        assert!(
            instances.iter().any(|(name, _)| name == "_Total"),
            "{instances:?}"
        );
    }
}
