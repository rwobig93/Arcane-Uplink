//! Process identity: `(pid, start time)` via `OpenProcess` +
//! `GetProcessTimes`, image path via `QueryFullProcessImageNameW`.
//!
//! [`ProcessKeyCache`] turns bare PIDs (ETW headers, TCP table rows) into
//! [`ProcessKey`]s and re-checks the start time every `revalidate_after`, so
//! a PID reused by a new process gets a new key instead of inheriting the old
//! process's flows. Events for a reused PID can still be misattributed for at
//! most one revalidation window.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use uplink_core::identity::ProcessKey;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

/// OS process lookups (Win32 at runtime, fakes in tests).
pub trait ProcessInfoProvider: Send + Sync {
    /// Creation time as FILETIME ticks, `None` if the process is gone or
    /// inaccessible.
    fn start_time_ticks(&self, pid: u32) -> Option<u64>;
    fn image_path(&self, pid: u32) -> Option<String>;
}

/// Win32 implementation. Some system processes deny
/// `PROCESS_QUERY_LIMITED_INFORMATION` to unelevated callers (spike 0-3);
/// both lookups then return `None`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32ProcessInfo;

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        // SAFETY: plain Win32 call; the handle is closed in `Drop`.
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .ok()
            .map(Self)
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle returned by `OpenProcess`.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl ProcessInfoProvider for Win32ProcessInfo {
    fn start_time_ticks(&self, pid: u32) -> Option<u64> {
        let handle = ProcessHandle::open(pid)?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: valid handle and out pointers to live stack values.
        unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) }
            .ok()?;
        Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    fn image_path(&self, pid: u32) -> Option<String> {
        let handle = ProcessHandle::open(pid)?;
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units; the API writes at most that.
        unsafe {
            QueryFullProcessImageNameW(
                handle.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

#[derive(Debug, Clone, Copy)]
struct CachedStart {
    start_time_ticks: u64,
    checked_at: Instant,
}

/// PID -> [`ProcessKey`] cache with start-time revalidation.
#[derive(Debug)]
pub struct ProcessKeyCache<P> {
    provider: P,
    entries: HashMap<u32, CachedStart>,
    revalidate_after: Duration,
    capacity: usize,
}

impl<P: ProcessInfoProvider> ProcessKeyCache<P> {
    pub const DEFAULT_REVALIDATE: Duration = Duration::from_secs(2);
    pub const DEFAULT_CAPACITY: usize = 16_384;

    pub fn new(provider: P, revalidate_after: Duration) -> Self {
        Self {
            provider,
            entries: HashMap::new(),
            revalidate_after,
            capacity: Self::DEFAULT_CAPACITY,
        }
    }

    /// Key for `pid` at `now`. When the start time cannot be read, a known
    /// process keeps its cached start time (it may have just exited while its
    /// last events drain); an unknown one gets `start_time_ticks: 0`.
    pub fn resolve(&mut self, pid: u32, now: Instant) -> ProcessKey {
        if let Some(entry) = self.entries.get(&pid) {
            if now.saturating_duration_since(entry.checked_at) < self.revalidate_after {
                return ProcessKey {
                    pid,
                    start_time_ticks: entry.start_time_ticks,
                };
            }
        }
        let start_time_ticks = match (self.provider.start_time_ticks(pid), self.entries.get(&pid)) {
            (Some(ticks), _) => ticks,
            (None, Some(entry)) => entry.start_time_ticks,
            (None, None) => 0,
        };
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&pid) {
            self.entries.clear();
        }
        self.entries.insert(
            pid,
            CachedStart {
                start_time_ticks,
                checked_at: now,
            },
        );
        ProcessKey {
            pid,
            start_time_ticks,
        }
    }

    pub fn provider(&self) -> &P {
        &self.provider
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
