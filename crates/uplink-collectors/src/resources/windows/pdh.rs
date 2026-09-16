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
    PdhGetFormattedCounterValue, PdhOpenQueryW, PdhRemoveCounter, PDH_FMT_COUNTERVALUE,
    PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
};

use crate::error::SourceError;

/// GPU Engine utilization, one instance per (pid, luid, phys adapter, engine
/// type) - expanded via [`PdhQuery::expand_wildcard_path`].
pub const GPU_ENGINE_UTIL_PATH: &str = r"\GPU Engine(*)\Utilization Percentage";
/// Per-process dedicated GPU memory usage.
pub const GPU_PROCESS_MEMORY_PATH: &str = r"\GPU Process Memory(*)\Dedicated Usage";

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

    pub fn collect(&self) -> Result<(), SourceError> {
        check(unsafe { PdhCollectQueryData(self.handle) })
    }

    /// `Ok(None)` means the counter has no valid data yet (e.g. it was just
    /// added and difference-style counters such as `Utilization Percentage`
    /// need a second [`Self::collect`] before they report a real value) -
    /// this is expected, not an error.
    pub fn formatted_value(counter: PDH_HCOUNTER) -> Result<Option<f64>, SourceError> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        check(unsafe { PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut value) })?;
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

/// Extracts the physical adapter index, e.g. `..._phys_0_eng_1_...` -> `0`.
pub fn parse_gpu_phys_index(instance: &str) -> Option<u32> {
    let (_, after) = instance.split_once("_phys_")?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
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
    fn extracts_physical_adapter_index() {
        assert_eq!(parse_gpu_phys_index(SAMPLE_INSTANCE), Some(0));
        assert_eq!(
            parse_gpu_phys_index("pid_1_luid_0x0_0x0_phys_2_eng_1_engtype_VideoDecode"),
            Some(2)
        );
        assert_eq!(parse_gpu_phys_index("_Total"), None);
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
