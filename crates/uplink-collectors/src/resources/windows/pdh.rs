//! Thin PDH (Performance Data Helper) query wrapper.
//!
//! Real PDH sessions (`PdhOpenQueryW`/`PdhAddCounterW`/`PdhCollectQueryData`)
//! are only reachable through [`PdhQuery`], used by the sampling loop in
//! [`super::sampler`]. The pure string-parsing helpers below - counter
//! instance-name extraction and `pid_<PID>` parsing - have no dependency on a
//! live PDH session, so they run as ordinary unit tests against recorded
//! instance-name fixtures (see `tests/fixtures/resources/pdh_instances.txt`),
//! per the plan's success criteria.
//!
//! WMI is 5-50x slower than PDH in a poll loop and is never used here, even
//! for GPU metrics (`\GPU Engine(*)`, `\GPU Process Memory(*)`).

use std::collections::{HashMap, HashSet};

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Performance::{
    PdhAddCounterW, PdhCloseQuery, PdhCollectQueryData, PdhExpandWildCardPathW,
    PdhGetFormattedCounterValue, PdhOpenQueryW, PdhRemoveCounter, PDH_CALC_NEGATIVE_DENOMINATOR,
    PDH_CALC_NEGATIVE_TIMEBASE, PDH_CALC_NEGATIVE_VALUE, PDH_CSTATUS_INVALID_DATA,
    PDH_CSTATUS_NO_COUNTER, PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_NO_OBJECT, PDH_FMT_COUNTERVALUE,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_INVALID_DATA, PDH_NO_DATA,
};

use super::dxgi::AdapterLuid;
use crate::error::SourceError;

/// GPU Engine utilization, one instance per (pid, luid, phys adapter, engine
/// type) - expanded via [`PdhQuery::expand_wildcard_path`].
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
// which have no documented 1:1 mapping. These paths, `sync_wildcard_counters`
// and `PdhQuery` are kept ready (and covered by the instance-parsing tests
// below) for a follow-up that wires a PDH-backed disk/network source the
// same way `gpu.rs` does for `\GPU Engine(*)`/`\GPU Process Memory(*)`,
// which sysinfo cannot see at all.
#[allow(dead_code)]
pub const PHYSICAL_DISK_READ_PATH: &str = r"\PhysicalDisk(*)\Disk Read Bytes/sec";
#[allow(dead_code)]
pub const PHYSICAL_DISK_WRITE_PATH: &str = r"\PhysicalDisk(*)\Disk Write Bytes/sec";
#[allow(dead_code)]
pub const NETWORK_RX_PATH: &str = r"\Network Interface(*)\Bytes Received/sec";
#[allow(dead_code)]
pub const NETWORK_TX_PATH: &str = r"\Network Interface(*)\Bytes Sent/sec";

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

    /// Adds a counter (which may itself be a wildcard path); prefer
    /// [`Self::expand_wildcard_path`] first for per-instance counters so
    /// each concrete instance can be attributed individually.
    pub fn add_counter(&mut self, path: &str) -> Result<PDH_HCOUNTER, SourceError> {
        let wide = HSTRING::from(path);
        let mut counter = PDH_HCOUNTER::default();
        check(unsafe { PdhAddCounterW(self.handle, &wide, 0, &mut counter) })?;
        Ok(counter)
    }

    /// Drops a counter previously returned by [`Self::add_counter`] (e.g. a
    /// GPU process instance that no longer exists).
    pub fn remove_counter(counter: PDH_HCOUNTER) -> Result<(), SourceError> {
        check(unsafe { PdhRemoveCounter(counter) })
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

    /// Expands a wildcard counter path (e.g. [`GPU_ENGINE_UTIL_PATH`]) into
    /// its concrete, currently-live instance paths.
    pub fn expand_wildcard_path(path: &str) -> Result<Vec<String>, SourceError> {
        let wide = HSTRING::from(path);
        let mut len: u32 = 0;
        // First call (no buffer) reports the required length via `len`.
        let _ = unsafe { PdhExpandWildCardPathW(PCWSTR::null(), &wide, None, &mut len, 0) };
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u16; len as usize];
        let status = unsafe {
            PdhExpandWildCardPathW(
                PCWSTR::null(),
                &wide,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                0,
            )
        };
        check(status)?;
        Ok(split_multi_sz(&buf))
    }
}

impl Drop for PdhQuery {
    fn drop(&mut self) {
        let _ = unsafe { PdhCloseQuery(self.handle) };
    }
}

/// Splits a Windows double-null-terminated `MULTI_SZ` buffer (as returned by
/// `PdhExpandWildCardPathW`) into individual strings.
fn split_multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// Extracts the instance name from a full PDH counter path, e.g.
/// `\GPU Engine(pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D)\Utilization Percentage`
/// -> `pid_1234_luid_0x0_0x1_phys_0_eng_0_engtype_3D`.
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

/// Expands `path`'s wildcard instances against `query`, adding PDH counters
/// for newly seen instances and removing ones that no longer exist (disk
/// unplugged, interface disabled, GPU process exited). Shared by the GPU,
/// disk and network interface PDH sources - each churns its instance set at
/// its own rate, but the sync algorithm is identical.
pub fn sync_wildcard_counters(
    query: &mut PdhQuery,
    counters: &mut HashMap<String, PDH_HCOUNTER>,
    path: &str,
) -> Result<(), SourceError> {
    let live_paths = PdhQuery::expand_wildcard_path(path)?;
    let mut live_instances = HashSet::with_capacity(live_paths.len());
    for full_path in &live_paths {
        let Some(instance) = parse_instance_name(full_path) else {
            continue;
        };
        live_instances.insert(instance.to_string());
        if !counters.contains_key(instance) {
            let counter = query.add_counter(full_path)?;
            counters.insert(instance.to_string(), counter);
        }
    }
    let stale: Vec<String> = counters
        .keys()
        .filter(|instance| !live_instances.contains(*instance))
        .cloned()
        .collect();
    for instance in stale {
        if let Some(counter) = counters.remove(&instance) {
            let _ = PdhQuery::remove_counter(counter);
        }
    }
    Ok(())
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
}
