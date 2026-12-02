//! Process identity: `(pid, start time)` via `OpenProcess` +
//! `GetProcessTimes`, image path via `QueryFullProcessImageNameW`.
//!
//! [`ProcessKeyCache`] turns bare PIDs (ETW headers, TCP table rows) into
//! [`ProcessKey`]s and re-checks the start time every `revalidate_after`, so
//! a PID reused by a new process gets a new key instead of inheriting the old
//! process's flows. Events for a reused PID can still be misattributed for at
//! most one revalidation window.

use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use uplink_core::identity::ProcessKey;
use windows::core::PWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, STILL_ACTIVE, WIN32_ERROR,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Why an image path lookup failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageLookupFailure {
    /// The process has exited, or its pid now belongs to a newer process.
    /// Retrying cannot succeed.
    Gone,
    /// `OpenProcess` failed with this Win32 error (usually access denied).
    Open(u32),
    /// `QueryFullProcessImageNameW` failed with this Win32 error.
    Query(u32),
    /// The provider gives no reason.
    Unavailable,
}

impl ImageLookupFailure {
    pub fn is_gone(self) -> bool {
        matches!(self, Self::Gone)
    }
}

impl fmt::Display for ImageLookupFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => f.write_str("process exited or its pid was reused"),
            Self::Open(code) => write!(f, "OpenProcess failed (Win32 error {code})"),
            Self::Query(code) => {
                write!(f, "QueryFullProcessImageNameW failed (Win32 error {code})")
            }
            Self::Unavailable => f.write_str("image path unavailable"),
        }
    }
}

/// OS process lookups (Win32 at runtime, fakes in tests).
pub trait ProcessInfoProvider: Send + Sync {
    /// Creation time as FILETIME ticks, `None` if the process is gone or
    /// inaccessible.
    fn start_time_ticks(&self, pid: u32) -> Option<u64>;
    fn image_path(&self, pid: u32) -> Option<String>;

    /// Image path of the process `key` names, with the reason on failure.
    /// A known start time (`key.start_time_ticks != 0`) that no longer
    /// matches the pid's current process means the original is gone.
    fn lookup_image(&self, key: ProcessKey) -> Result<String, ImageLookupFailure> {
        if key.start_time_ticks != 0 {
            if let Some(current) = self.start_time_ticks(key.pid) {
                if current != key.start_time_ticks {
                    return Err(ImageLookupFailure::Gone);
                }
            }
        }
        self.image_path(key.pid)
            .ok_or(ImageLookupFailure::Unavailable)
    }
}

/// Win32 implementation. Some system processes deny
/// `PROCESS_QUERY_LIMITED_INFORMATION` to unelevated callers (spike 0-3);
/// both lookups then return `None`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32ProcessInfo;

struct ProcessHandle(HANDLE);

impl ProcessHandle {
    fn open(pid: u32) -> Option<Self> {
        Self::try_open(pid).ok()
    }

    /// Opens `pid`; `ERROR_INVALID_PARAMETER` (no such process) maps to
    /// [`ImageLookupFailure::Gone`].
    fn try_open(pid: u32) -> Result<Self, ImageLookupFailure> {
        if pid == 0 {
            return Err(ImageLookupFailure::Unavailable);
        }
        // SAFETY: plain Win32 call; the handle is closed in `Drop`.
        match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => Ok(Self(handle)),
            Err(err) => match win32_code(&err) {
                code if code == ERROR_INVALID_PARAMETER.0 => Err(ImageLookupFailure::Gone),
                code => Err(ImageLookupFailure::Open(code)),
            },
        }
    }

    fn start_time_ticks(&self) -> Option<u64> {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: valid handle and out pointers to live stack values.
        unsafe { GetProcessTimes(self.0, &mut creation, &mut exit, &mut kernel, &mut user) }
            .ok()?;
        Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }

    fn image_path(&self) -> Result<String, u32> {
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units; the API writes at most that.
        unsafe {
            QueryFullProcessImageNameW(
                self.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .map_err(|err| win32_code(&err))?;
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn has_exited(&self) -> bool {
        let mut code = 0u32;
        // SAFETY: valid handle and an out pointer to a live stack value.
        unsafe { GetExitCodeProcess(self.0, &mut code) }
            .is_ok_and(|()| code != STILL_ACTIVE.0 as u32)
    }
}

fn win32_code(err: &windows::core::Error) -> u32 {
    WIN32_ERROR::from_error(err).map_or(err.code().0 as u32, |code| code.0)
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
        ProcessHandle::open(pid)?.start_time_ticks()
    }

    fn image_path(&self, pid: u32) -> Option<String> {
        ProcessHandle::open(pid)?.image_path().ok()
    }

    fn lookup_image(&self, key: ProcessKey) -> Result<String, ImageLookupFailure> {
        let handle = ProcessHandle::try_open(key.pid)?;
        if key.start_time_ticks != 0
            && handle
                .start_time_ticks()
                .is_some_and(|current| current != key.start_time_ticks)
        {
            return Err(ImageLookupFailure::Gone);
        }
        // An exited process whose handle is still held elsewhere can often
        // still be queried, so the exit check only classifies a failure.
        handle.image_path().map_err(|code| {
            if handle.has_exited() {
                ImageLookupFailure::Gone
            } else {
                ImageLookupFailure::Query(code)
            }
        })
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
