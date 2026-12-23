//! System memory breakdown on Windows, read on demand.
//!
//! - `GetPerformanceInfo`: total physical memory and the paged and nonpaged
//!   kernel pools. Its `SystemCache` already includes the standby list, so it
//!   is deliberately unused.
//! - `NtQuerySystemInformation(SystemMemoryListInformation)`: the free,
//!   zeroed, modified and standby page lists. Recent Windows 11 builds answer
//!   it without any privilege; where the kernel refuses it for want of
//!   `SeProfileSingleProcessPrivilege` (held but not enabled by LocalSystem
//!   and elevated administrators), that privilege is enabled once on the
//!   process token and the query retried. Without it the list figures are
//!   `None`.
//! - The `Memory Compression` process's working set: the compressed store.
//!
//! Every source fails soft to `None` and logs its first failure only.

use std::mem::size_of;

use uplink_core::time::now_unix_ms;
use uplink_proto::resources::MemoryBreakdown;
use windows::core::PCWSTR;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    SE_PROF_SINGLE_PROCESS_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::SystemInformation::{
    GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::process_table::{RawProcess, SystemProcessTable};
use crate::resources::service::MemoryBreakdownSource;

/// `SystemMemoryListInformation` in `SYSTEM_INFORMATION_CLASS` (phnt
/// `ntexapi.h`); the `windows` crate does not name it.
const SYSTEM_MEMORY_LIST_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(80);

/// `SYSTEM_MEMORY_LIST_INFORMATION` from phnt `ntexapi.h`; not in the
/// `windows` crate. Every field is a page count. The kernel refuses any
/// other buffer length, so a layout change fails the call instead of
/// misreading it.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SystemMemoryListInformation {
    zero_page_count: usize,
    free_page_count: usize,
    modified_page_count: usize,
    modified_no_write_page_count: usize,
    bad_page_count: usize,
    /// Standby list pages by priority 0-7.
    page_count_by_priority: [usize; 8],
    repurposed_pages_by_priority: [usize; 8],
    modified_page_count_page_file: usize,
}

const _: () = {
    use std::mem::offset_of;
    let word = size_of::<usize>();
    assert!(size_of::<SystemMemoryListInformation>() == 22 * word);
    assert!(offset_of!(SystemMemoryListInformation, zero_page_count) == 0);
    assert!(offset_of!(SystemMemoryListInformation, free_page_count) == word);
    assert!(offset_of!(SystemMemoryListInformation, modified_page_count) == 2 * word);
    assert!(offset_of!(SystemMemoryListInformation, modified_no_write_page_count) == 3 * word);
    assert!(offset_of!(SystemMemoryListInformation, bad_page_count) == 4 * word);
    assert!(offset_of!(SystemMemoryListInformation, page_count_by_priority) == 5 * word);
    assert!(offset_of!(SystemMemoryListInformation, repurposed_pages_by_priority) == 13 * word);
    assert!(offset_of!(SystemMemoryListInformation, modified_page_count_page_file) == 21 * word);
};

const MEMORY_COMPRESSION: &str = "Memory Compression";

/// `STATUS_PRIVILEGE_NOT_HELD` and `STATUS_ACCESS_DENIED`: the refusals
/// enabling the privilege can cure.
const PRIVILEGE_REFUSALS: [u32; 2] = [0xC000_0061, 0xC000_0022];

type ListQuery = fn() -> Result<SystemMemoryListInformation, u32>;
type PrivilegeEnabler = fn() -> Result<(), String>;

/// Where enabling `SeProfileSingleProcessPrivilege` stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListAccess {
    /// Not needed so far.
    Untried,
    Granted,
    /// It could not be enabled; the lists are not queried again.
    Refused,
}

/// A failure logged the first time only.
#[derive(Default)]
struct LogOnce(bool);

impl LogOnce {
    fn warn(&mut self, what: &str, detail: &str) {
        if !std::mem::replace(&mut self.0, true) {
            tracing::warn!(detail = %detail, "memory breakdown: {what} unavailable");
        }
    }
}

/// Reads [`MemoryBreakdown`]s; owned by the resources service and called
/// from a blocking task.
pub struct WindowsMemoryBreakdown {
    /// Scales the page lists when `GetPerformanceInfo` fails.
    page_size: u64,
    list_access: ListAccess,
    query_lists: ListQuery,
    enable_privilege: PrivilegeEnabler,
    /// Created on the first read: its buffer is only needed while someone
    /// asks for breakdowns.
    processes: Option<SystemProcessTable>,
    performance_failure: LogOnce,
    list_failure: LogOnce,
    process_failure: LogOnce,
}

impl WindowsMemoryBreakdown {
    pub fn new() -> Self {
        Self::with_lists(query_memory_lists, enable_profile_privilege)
    }

    fn with_lists(query_lists: ListQuery, enable_privilege: PrivilegeEnabler) -> Self {
        let mut info = SYSTEM_INFO::default();
        // SAFETY: out parameter; GetSystemInfo cannot fail.
        unsafe { GetSystemInfo(&mut info) };
        Self {
            page_size: u64::from(info.dwPageSize),
            list_access: ListAccess::Untried,
            query_lists,
            enable_privilege,
            processes: None,
            performance_failure: LogOnce::default(),
            list_failure: LogOnce::default(),
            process_failure: LogOnce::default(),
        }
    }

    pub fn read(&mut self) -> MemoryBreakdown {
        let performance = self.performance();
        let lists = self.memory_lists();
        let compressed = self.compressed();
        let mut breakdown = breakdown_from(
            performance.as_ref(),
            lists.as_ref(),
            self.page_size,
            compressed,
        );
        if performance.is_none() {
            breakdown.total = total_physical().unwrap_or(0);
        }
        breakdown.sampled_unix_ms = now_unix_ms();
        breakdown
    }

    fn performance(&mut self) -> Option<PERFORMANCE_INFORMATION> {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a writable PERFORMANCE_INFORMATION of the size passed.
        match unsafe { GetPerformanceInfo(&mut info, info.cb) } {
            Ok(()) => Some(info),
            Err(err) => {
                self.performance_failure
                    .warn("kernel pool figures", &err.to_string());
                None
            }
        }
    }

    fn memory_lists(&mut self) -> Option<SystemMemoryListInformation> {
        if self.list_access == ListAccess::Refused {
            return None;
        }
        let mut result = (self.query_lists)();
        let refused = matches!(result, Err(status) if PRIVILEGE_REFUSALS.contains(&status));
        if refused && self.list_access == ListAccess::Untried {
            match (self.enable_privilege)() {
                Ok(()) => {
                    self.list_access = ListAccess::Granted;
                    result = (self.query_lists)();
                }
                Err(reason) => {
                    tracing::info!(
                        reason = %reason,
                        "memory breakdown: free, standby and modified figures need \
                         SeProfileSingleProcessPrivilege and are not reported"
                    );
                    self.list_access = ListAccess::Refused;
                    return None;
                }
            }
        }
        match result {
            Ok(lists) => Some(lists),
            Err(status) => {
                self.list_failure
                    .warn("memory list figures", &format!("NTSTATUS {status:#010x}"));
                None
            }
        }
    }

    fn compressed(&mut self) -> Option<u64> {
        let table = self.processes.get_or_insert_with(SystemProcessTable::new);
        match table.snapshot() {
            Ok(processes) => Some(memory_compression_working_set(&processes)),
            Err(err) => {
                self.process_failure
                    .warn("compressed memory figure", &err.to_string());
                None
            }
        }
    }
}

impl Default for WindowsMemoryBreakdown {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryBreakdownSource for WindowsMemoryBreakdown {
    fn read(&mut self) -> MemoryBreakdown {
        WindowsMemoryBreakdown::read(self)
    }
}

/// Converts the raw API figures (page counts) to bytes. `page_size` scales
/// the lists when `performance` is absent; otherwise its own page size
/// does. `sampled_unix_ms` is left for the caller.
fn breakdown_from(
    performance: Option<&PERFORMANCE_INFORMATION>,
    lists: Option<&SystemMemoryListInformation>,
    page_size: u64,
    compressed: Option<u64>,
) -> MemoryBreakdown {
    let page_size = performance.map_or(page_size, |info| info.PageSize as u64);
    let bytes = |pages: usize| (pages as u64).saturating_mul(page_size);
    let pages_sum = |pages: &[usize]| {
        pages
            .iter()
            .fold(0u64, |sum, count| sum.saturating_add(*count as u64))
            .saturating_mul(page_size)
    };
    MemoryBreakdown {
        total: performance.map_or(0, |info| bytes(info.PhysicalTotal)),
        free: lists.map(|lists| pages_sum(&[lists.free_page_count, lists.zero_page_count])),
        cache_standby: lists.map(|lists| pages_sum(&lists.page_count_by_priority)),
        modified: lists.map(|lists| {
            pages_sum(&[
                lists.modified_page_count,
                lists.modified_no_write_page_count,
            ])
        }),
        compressed,
        kernel_paged: performance.map(|info| bytes(info.KernelPaged)),
        kernel_nonpaged: performance.map(|info| bytes(info.KernelNonpaged)),
        ..MemoryBreakdown::default()
    }
}

fn memory_compression_working_set(processes: &[RawProcess]) -> u64 {
    processes
        .iter()
        .filter(|process| process.image_name.eq_ignore_ascii_case(MEMORY_COMPRESSION))
        .map(|process| process.working_set_bytes)
        .sum()
}

fn total_physical() -> Option<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a writable MEMORYSTATUSEX with `dwLength` set.
    unsafe { GlobalMemoryStatusEx(&mut status) }
        .ok()
        .map(|()| status.ullTotalPhys)
}

fn query_memory_lists() -> Result<SystemMemoryListInformation, u32> {
    let mut info = SystemMemoryListInformation::default();
    let mut returned = 0u32;
    // SAFETY: `info` is a writable buffer of exactly the length passed.
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&mut info as *mut SystemMemoryListInformation).cast(),
            size_of::<SystemMemoryListInformation>() as u32,
            &mut returned,
        )
    };
    if status.is_ok() {
        Ok(info)
    } else {
        Err(status.0 as u32)
    }
}

/// Enables `SeProfileSingleProcessPrivilege` on the process token. It stays
/// enabled for the life of the process; it allows profiling and memory list
/// operations, none of which the agent performs beyond this query.
fn enable_profile_privilege() -> Result<(), String> {
    let mut token = HANDLE::default();
    // SAFETY: out parameter for the token handle.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .map_err(|err| format!("OpenProcessToken: {err}"))?;
    let result = enable_privilege(token, SE_PROF_SINGLE_PROCESS_NAME);
    // SAFETY: `token` was opened above and is closed once.
    let _ = unsafe { CloseHandle(token) };
    result
}

fn enable_privilege(token: HANDLE, name: PCWSTR) -> Result<(), String> {
    let mut luid = LUID::default();
    // SAFETY: `name` is a static privilege name; `luid` is an out parameter.
    unsafe { LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid) }
        .map_err(|err| format!("LookupPrivilegeValueW: {err}"))?;
    let privileges = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: `privileges` is a valid single-entry list; no previous state is requested.
    unsafe { AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None) }
        .map_err(|err| format!("AdjustTokenPrivileges: {err}"))?;
    // AdjustTokenPrivileges succeeds when the token lacks the privilege and
    // reports that only through the last error.
    // SAFETY: reads the calling thread's last error.
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err("the account does not hold SeProfileSingleProcessPrivilege".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn process(name: &str, working_set_bytes: u64) -> RawProcess {
        RawProcess {
            pid: 1,
            create_time: 0,
            cpu_time_100ns: 0,
            working_set_bytes,
            read_bytes: 0,
            write_bytes: 0,
            image_name: name.into(),
        }
    }

    #[test]
    fn page_counts_scale_by_page_size_into_their_fields() {
        let performance = PERFORMANCE_INFORMATION {
            PhysicalTotal: 1_000,
            PhysicalAvailable: 600,
            // Includes the standby list; must not reach any field.
            SystemCache: 450,
            KernelTotal: 50,
            KernelPaged: 30,
            KernelNonpaged: 20,
            PageSize: 8_192,
            ..Default::default()
        };
        let lists = SystemMemoryListInformation {
            zero_page_count: 100,
            free_page_count: 40,
            modified_page_count: 25,
            modified_no_write_page_count: 5,
            bad_page_count: 7,
            page_count_by_priority: [1, 2, 3, 4, 5, 6, 7, 8],
            repurposed_pages_by_priority: [1_000; 8],
            modified_page_count_page_file: 25,
        };
        let page = 8_192;
        let breakdown = breakdown_from(Some(&performance), Some(&lists), 4_096, Some(123_456));
        assert_eq!(
            breakdown,
            MemoryBreakdown {
                total: 1_000 * page,
                free: Some(140 * page),
                apps_private: None,
                cache_standby: Some(36 * page),
                modified: Some(30 * page),
                compressed: Some(123_456),
                kernel_paged: Some(30 * page),
                kernel_nonpaged: Some(20 * page),
                kernel_other: None,
                shared: None,
                hugepages: None,
                sampled_unix_ms: 0,
            }
        );
    }

    #[test]
    fn lists_without_performance_info_use_the_system_page_size() {
        let lists = SystemMemoryListInformation {
            zero_page_count: 3,
            free_page_count: 2,
            page_count_by_priority: [1; 8],
            ..Default::default()
        };
        let breakdown = breakdown_from(None, Some(&lists), 16_384, None);
        assert_eq!(breakdown.total, 0);
        assert_eq!(breakdown.free, Some(5 * 16_384));
        assert_eq!(breakdown.cache_standby, Some(8 * 16_384));
        assert_eq!(breakdown.kernel_paged, None);
    }

    #[test]
    fn missing_lists_leave_list_fields_empty() {
        let performance = PERFORMANCE_INFORMATION {
            PhysicalTotal: 10,
            KernelPaged: 1,
            KernelNonpaged: 1,
            PageSize: 4_096,
            ..Default::default()
        };
        let breakdown = breakdown_from(Some(&performance), None, 4_096, None);
        assert_eq!(breakdown.total, 40_960);
        assert_eq!(breakdown.free, None);
        assert_eq!(breakdown.cache_standby, None);
        assert_eq!(breakdown.modified, None);
        assert_eq!(breakdown.kernel_paged, Some(4_096));
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn the_list_struct_matches_the_64_bit_kernel_layout() {
        use std::mem::offset_of;
        assert_eq!(size_of::<SystemMemoryListInformation>(), 176);
        assert_eq!(offset_of!(SystemMemoryListInformation, free_page_count), 8);
        assert_eq!(
            offset_of!(SystemMemoryListInformation, modified_no_write_page_count),
            24
        );
        assert_eq!(
            offset_of!(SystemMemoryListInformation, page_count_by_priority),
            40
        );
        assert_eq!(
            offset_of!(SystemMemoryListInformation, repurposed_pages_by_priority),
            104
        );
        assert_eq!(
            offset_of!(SystemMemoryListInformation, modified_page_count_page_file),
            168
        );
    }

    #[test]
    fn the_compressed_store_is_the_memory_compression_working_set() {
        let processes = [
            process("System", 1_000),
            process("memory compression", 4_096),
            process("Registry", 2_000),
            process("Code.exe", 9_000),
        ];
        assert_eq!(memory_compression_working_set(&processes), 4_096);
        assert_eq!(memory_compression_working_set(&processes[..1]), 0);
    }

    const STATUS_PRIVILEGE_NOT_HELD: u32 = 0xC000_0061;

    fn lists() -> SystemMemoryListInformation {
        SystemMemoryListInformation {
            zero_page_count: 1,
            free_page_count: 1,
            page_count_by_priority: [1; 8],
            ..Default::default()
        }
    }

    #[test]
    fn a_refused_privilege_reports_no_list_figures_without_failing() {
        static QUERIES: AtomicU32 = AtomicU32::new(0);
        fn query() -> Result<SystemMemoryListInformation, u32> {
            QUERIES.fetch_add(1, Ordering::SeqCst);
            Err(STATUS_PRIVILEGE_NOT_HELD)
        }
        fn refuse() -> Result<(), String> {
            Err("not held".into())
        }
        let mut reader = WindowsMemoryBreakdown::with_lists(query, refuse);
        let breakdown = reader.read();
        assert_eq!(reader.list_access, ListAccess::Refused);
        assert_eq!(breakdown.free, None);
        assert_eq!(breakdown.cache_standby, None);
        assert_eq!(breakdown.modified, None);
        assert!(breakdown.total > 0);
        assert!(breakdown.kernel_paged.is_some_and(|bytes| bytes > 0));
        assert!(breakdown.sampled_unix_ms > 0);

        reader.read();
        assert_eq!(QUERIES.load(Ordering::SeqCst), 1, "not queried again");
    }

    #[test]
    fn the_privilege_is_enabled_only_when_the_query_is_refused() {
        static QUERIES: AtomicU32 = AtomicU32::new(0);
        static ENABLES: AtomicU32 = AtomicU32::new(0);
        fn query() -> Result<SystemMemoryListInformation, u32> {
            match QUERIES.fetch_add(1, Ordering::SeqCst) {
                0 => Err(STATUS_PRIVILEGE_NOT_HELD),
                _ => Ok(lists()),
            }
        }
        fn enable() -> Result<(), String> {
            ENABLES.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        let mut reader = WindowsMemoryBreakdown::with_lists(query, enable);
        let breakdown = reader.read();
        assert_eq!(reader.list_access, ListAccess::Granted);
        assert_eq!(ENABLES.load(Ordering::SeqCst), 1);
        assert_eq!(QUERIES.load(Ordering::SeqCst), 2);
        assert!(breakdown.free.is_some_and(|bytes| bytes > 0));

        reader.read();
        assert_eq!(ENABLES.load(Ordering::SeqCst), 1);
        assert_eq!(QUERIES.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn an_answered_query_never_enables_the_privilege() {
        fn query() -> Result<SystemMemoryListInformation, u32> {
            Ok(lists())
        }
        fn enable() -> Result<(), String> {
            panic!("the privilege was not needed");
        }
        let mut reader = WindowsMemoryBreakdown::with_lists(query, enable);
        assert!(reader.read().cache_standby.is_some());
        assert_eq!(reader.list_access, ListAccess::Untried);
    }

    #[test]
    fn another_list_failure_is_soft_and_skips_the_privilege() {
        fn query() -> Result<SystemMemoryListInformation, u32> {
            // STATUS_INFO_LENGTH_MISMATCH: a layout the kernel no longer accepts.
            Err(0xC000_0004)
        }
        fn enable() -> Result<(), String> {
            panic!("a length mismatch is not a privilege problem");
        }
        let mut reader = WindowsMemoryBreakdown::with_lists(query, enable);
        assert_eq!(reader.read().free, None);
        assert!(reader.list_failure.0);
    }

    #[test]
    fn the_live_host_reports_consistent_figures() {
        let breakdown = WindowsMemoryBreakdown::new().read();
        assert_eq!(Some(breakdown.total), total_physical());
        assert!(breakdown.compressed.is_some());
        if let (Some(free), Some(standby), Some(modified)) =
            (breakdown.free, breakdown.cache_standby, breakdown.modified)
        {
            assert!(free + standby + modified <= breakdown.total);
        }
    }
}
