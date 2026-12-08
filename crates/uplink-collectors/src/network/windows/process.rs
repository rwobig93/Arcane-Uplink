//! Process identity: `(pid, start time)` via `OpenProcess` +
//! `GetProcessTimes`, image path via the ETW process start record,
//! `QueryFullProcessImageNameW` or `NtQuerySystemInformation` (see
//! [`lookup_image_in_order`]).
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
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, NTSTATUS, STILL_ACTIVE, UNICODE_STRING,
    WIN32_ERROR,
};
use windows::Win32::Security::{
    GetSidIdentifierAuthority, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
    IsValidSid, TokenUser, PSID, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use super::lifecycle::{ImagePath, ProcessLifecycle};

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

    /// File name of the process that started `key` (`powershell.exe`), when
    /// known.
    fn parent_name(&self, _key: ProcessKey) -> Option<String> {
        None
    }

    /// String SID of the account the process `key` names runs as
    /// (`S-1-5-18`), when its token is readable.
    fn token_user_sid(&self, _key: ProcessKey) -> Option<String> {
        None
    }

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

/// The image sources [`lookup_image_in_order`] consults.
pub trait ImageSources {
    /// The process's start event record (ETW), if captured.
    fn recorded(&self, key: ProcessKey) -> Option<ImagePath>;
    /// `OpenProcess` + `QueryFullProcessImageNameW`, start time checked.
    fn open_process(&self, key: ProcessKey) -> Result<String, ImageLookupFailure>;
    /// Image of whatever process owns `pid` now, without opening it.
    fn system_query(&self, pid: u32) -> Result<ImagePath, ImageLookupFailure>;
}

/// Image lookup order: recorded start event (DOS form) -> `OpenProcess` ->
/// `NtQuerySystemInformation` (protected processes that deny
/// `OpenProcess`) -> a recorded path without a drive letter -> the
/// `OpenProcess` failure, which the attributor treats as pending or gone.
pub fn lookup_image_in_order(
    sources: &impl ImageSources,
    key: ProcessKey,
) -> Result<String, ImageLookupFailure> {
    let recorded = sources.recorded(key);
    if let Some(ImagePath::Dos(path)) = recorded {
        return Ok(path);
    }
    let failure = match sources.open_process(key) {
        Ok(path) => return Ok(path),
        // The pid no longer names this process, so a pid-only query would
        // describe a different one.
        Err(ImageLookupFailure::Gone) => ImageLookupFailure::Gone,
        Err(failure) => match sources.system_query(key.pid) {
            Ok(image) => return Ok(image.as_str().to_string()),
            Err(ImageLookupFailure::Gone) => ImageLookupFailure::Gone,
            Err(_) => failure,
        },
    };
    match recorded {
        Some(image) => Ok(image.as_str().to_string()),
        None => Err(failure),
    }
}

/// Decides whether a process is a system process: the System Idle and
/// System pseudo-processes, or a token user of SYSTEM, LocalService,
/// NetworkService or a per-service SID. When the token cannot be read, an
/// image under `%SystemRoot%` counts instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemProcessRule {
    /// Normalised `%SystemRoot%` (see [`Self::normalise`]).
    system_root: Option<String>,
}

impl SystemProcessRule {
    const SYSTEM_SIDS: [&'static str; 3] = ["S-1-5-18", "S-1-5-19", "S-1-5-20"];
    const SERVICE_SID_PREFIX: &'static str = "S-1-5-80-";

    pub fn new(system_root: Option<&str>) -> Self {
        Self {
            system_root: system_root
                .map(Self::normalise)
                .filter(|root| !root.is_empty()),
        }
    }

    /// The rule for this machine's `%SystemRoot%`.
    pub fn from_env() -> Self {
        Self::new(std::env::var("SystemRoot").ok().as_deref())
    }

    pub fn is_system_sid(sid: &str) -> bool {
        let sid = sid.trim().to_ascii_uppercase();
        Self::SYSTEM_SIDS.contains(&sid.as_str()) || sid.starts_with(Self::SERVICE_SID_PREFIX)
    }

    /// Case-insensitive, `/` read as `\`, without a `\\?\` prefix or a
    /// trailing separator.
    fn normalise(path: &str) -> String {
        let path = path.trim().replace('/', "\\");
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        path.trim_end_matches('\\').to_lowercase()
    }

    pub fn is_under_system_root(&self, image: &str) -> bool {
        let Some(root) = &self.system_root else {
            return false;
        };
        Self::normalise(image)
            .strip_prefix(root.as_str())
            .is_some_and(|rest| rest.starts_with('\\'))
    }

    /// `token_sid` decides when known; otherwise the image path does.
    pub fn classify(&self, pid: u32, token_sid: Option<&str>, image: Option<&str>) -> bool {
        if matches!(pid, 0 | 4) {
            return true;
        }
        match token_sid {
            Some(sid) => Self::is_system_sid(sid),
            None => image.is_some_and(|image| self.is_under_system_root(image)),
        }
    }
}

/// `S-1-<authority>-<sub>...` as `ConvertSidToStringSidW` writes it: the
/// 48-bit big-endian authority in decimal below 2^32, else in hex.
pub fn format_sid(authority: [u8; 6], sub_authorities: &[u32]) -> String {
    let value = authority
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    let mut sid = if value < 1 << 32 {
        format!("S-1-{value}")
    } else {
        format!("S-1-0x{value:012X}")
    };
    for sub in sub_authorities {
        sid.push('-');
        sid.push_str(&sub.to_string());
    }
    sid
}

/// Win32 implementation. Some system processes deny
/// `PROCESS_QUERY_LIMITED_INFORMATION` to unelevated callers;
/// `start_time_ticks` and `image_path` then return `None`, while
/// `lookup_image` falls back to `NtQuerySystemInformation`. `lookup_image`
/// and `parent_name` consult [`ProcessLifecycle::global`] first, which the
/// ETW session fills from process start events.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32ProcessInfo;

impl ImageSources for Win32ProcessInfo {
    fn recorded(&self, key: ProcessKey) -> Option<ImagePath> {
        ProcessLifecycle::global()
            .record(key, Instant::now())
            .map(|record| record.image)
    }

    fn open_process(&self, key: ProcessKey) -> Result<String, ImageLookupFailure> {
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

    fn system_query(&self, pid: u32) -> Result<ImagePath, ImageLookupFailure> {
        let nt_path = system_process_image(pid)?;
        Ok(ProcessLifecycle::global().image_path(&nt_path, Instant::now()))
    }
}

/// `SystemProcessIdInformation`: image name for a pid, readable for any
/// process including protected ones. Undocumented but stable since Vista
/// (used by Process Explorer and System Informer).
const SYSTEM_PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(88);
const STATUS_INFO_LENGTH_MISMATCH: NTSTATUS = NTSTATUS(0xC000_0004_u32 as i32);
const STATUS_INVALID_CID: NTSTATUS = NTSTATUS(0xC000_000B_u32 as i32);

#[repr(C)]
struct SystemProcessIdInformation {
    process_id: usize,
    image_name: UNICODE_STRING,
}

/// NT path of the process that owns `pid` now, e.g.
/// `\Device\HarddiskVolume3\Windows\System32\lsass.exe`.
pub fn system_process_image(pid: u32) -> Result<String, ImageLookupFailure> {
    if pid == 0 {
        return Err(ImageLookupFailure::Unavailable);
    }
    let mut capacity: u16 = 520;
    for _ in 0..2 {
        let mut buf = vec![0u16; usize::from(capacity / 2)];
        let mut info = SystemProcessIdInformation {
            process_id: pid as usize,
            image_name: UNICODE_STRING {
                Length: 0,
                MaximumLength: capacity,
                Buffer: PWSTR(buf.as_mut_ptr()),
            },
        };
        // SAFETY: `info` is the documented-by-convention input/output struct
        // for class 88 and its buffer holds `MaximumLength` bytes.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_ID_INFORMATION,
                std::ptr::from_mut(&mut info).cast(),
                std::mem::size_of::<SystemProcessIdInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        if status.is_ok() {
            let len = usize::from(info.image_name.Length / 2).min(buf.len());
            if info.image_name.Buffer.is_null() || len == 0 {
                return Err(ImageLookupFailure::Unavailable);
            }
            return Ok(String::from_utf16_lossy(&buf[..len]));
        }
        match status {
            // The output `MaximumLength` is a size that would have sufficed.
            STATUS_INFO_LENGTH_MISMATCH if info.image_name.MaximumLength > capacity => {
                capacity = info.image_name.MaximumLength;
            }
            STATUS_INVALID_CID => return Err(ImageLookupFailure::Gone),
            _ => return Err(ImageLookupFailure::Unavailable),
        }
    }
    Err(ImageLookupFailure::Unavailable)
}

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

    /// The token user's SID string; `None` when the token is not readable.
    fn token_user_sid(&self) -> Option<String> {
        let mut raw = HANDLE::default();
        // SAFETY: valid process handle and an out pointer to a live value;
        // the token handle is closed by `TokenHandle`.
        unsafe { OpenProcessToken(self.0, TOKEN_QUERY, &mut raw) }.ok()?;
        let token = TokenHandle(raw);
        let mut len = 0u32;
        // SAFETY: size query with no buffer; the expected failure is
        // ERROR_INSUFFICIENT_BUFFER with `len` set.
        let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
        if (len as usize) < std::mem::size_of::<TOKEN_USER>() {
            return None;
        }
        // u64 storage keeps TOKEN_USER and the SID after it aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` holds at least `len` bytes.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            )
        }
        .ok()?;
        // SAFETY: the call filled `buf` with a TOKEN_USER whose SID points
        // into the same buffer, which outlives this read.
        let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
        sid_string(user.User.Sid)
    }
}

/// Formats a SID read from a live buffer.
fn sid_string(sid: PSID) -> Option<String> {
    // SAFETY: `sid` points into a buffer the caller keeps alive; it is
    // checked with IsValidSid before any other accessor reads it.
    unsafe {
        if sid.is_invalid() || !IsValidSid(sid).as_bool() {
            return None;
        }
        let authority = (*GetSidIdentifierAuthority(sid)).Value;
        let count = u32::from(*GetSidSubAuthorityCount(sid));
        let subs: Vec<u32> = (0..count).map(|i| *GetSidSubAuthority(sid, i)).collect();
        Some(format_sid(authority, &subs))
    }
}

struct TokenHandle(HANDLE);

impl Drop for TokenHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle returned by `OpenProcessToken`.
        unsafe {
            let _ = CloseHandle(self.0);
        }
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
        lookup_image_in_order(self, key)
    }

    fn token_user_sid(&self, key: ProcessKey) -> Option<String> {
        let handle = ProcessHandle::open(key.pid)?;
        if key.start_time_ticks != 0 && handle.start_time_ticks()? != key.start_time_ticks {
            return None;
        }
        handle.token_user_sid()
    }

    /// From the recorded start event: the parent's own record, else the
    /// live parent if it started no later than the child (an older start
    /// time means the parent pid was reused).
    fn parent_name(&self, key: ProcessKey) -> Option<String> {
        let lifecycle = ProcessLifecycle::global();
        let now = Instant::now();
        let child = lifecycle.record(key, now)?;
        if child.parent_pid == 0 {
            return None;
        }
        if let Some(parent) = lifecycle.parent(&child, now) {
            return parent.image.file_name().map(str::to_string);
        }
        let handle = ProcessHandle::open(child.parent_pid)?;
        let started = handle.start_time_ticks()?;
        if child.key.start_time_ticks != 0 && started > child.key.start_time_ticks {
            return None;
        }
        let path = handle.image_path().ok()?;
        ImagePath::Dos(path).file_name().map(str::to_string)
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Scripted sources that log which ones were consulted.
    struct FakeSources {
        recorded: Option<ImagePath>,
        open: Result<String, ImageLookupFailure>,
        system: Result<ImagePath, ImageLookupFailure>,
        calls: RefCell<Vec<&'static str>>,
    }

    impl FakeSources {
        fn new(
            recorded: Option<ImagePath>,
            open: Result<String, ImageLookupFailure>,
            system: Result<ImagePath, ImageLookupFailure>,
        ) -> Self {
            Self {
                recorded,
                open,
                system,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl ImageSources for FakeSources {
        fn recorded(&self, _key: ProcessKey) -> Option<ImagePath> {
            self.calls.borrow_mut().push("recorded");
            self.recorded.clone()
        }

        fn open_process(&self, _key: ProcessKey) -> Result<String, ImageLookupFailure> {
            self.calls.borrow_mut().push("open");
            self.open.clone()
        }

        fn system_query(&self, _pid: u32) -> Result<ImagePath, ImageLookupFailure> {
            self.calls.borrow_mut().push("system");
            self.system.clone()
        }
    }

    const KEY: ProcessKey = ProcessKey {
        pid: 4_812,
        start_time_ticks: 77,
    };
    const DENIED: ImageLookupFailure = ImageLookupFailure::Open(5);

    fn dos(path: &str) -> ImagePath {
        ImagePath::Dos(path.to_string())
    }

    fn device(path: &str) -> ImagePath {
        ImagePath::Device(path.to_string())
    }

    #[test]
    fn a_recorded_start_event_wins_without_touching_the_os() {
        let sources = FakeSources::new(
            Some(dos(r"C:\git\git.exe")),
            Ok(r"C:\other.exe".into()),
            Ok(dos(r"C:\other.exe")),
        );
        assert_eq!(
            lookup_image_in_order(&sources, KEY).as_deref(),
            Ok(r"C:\git\git.exe")
        );
        assert_eq!(*sources.calls.borrow(), ["recorded"]);
    }

    #[test]
    fn open_process_is_next_and_preferred_over_a_device_path() {
        let sources = FakeSources::new(
            Some(device(r"\Device\Volume{x}\git.exe")),
            Ok(r"\?\Volume{x}\git.exe".into()),
            Err(ImageLookupFailure::Unavailable),
        );
        assert_eq!(
            lookup_image_in_order(&sources, KEY).as_deref(),
            Ok(r"\?\Volume{x}\git.exe")
        );
        assert_eq!(*sources.calls.borrow(), ["recorded", "open"]);
    }

    #[test]
    fn a_denied_open_falls_back_to_the_system_query() {
        let sources =
            FakeSources::new(None, Err(DENIED), Ok(dos(r"C:\Windows\System32\lsass.exe")));
        assert_eq!(
            lookup_image_in_order(&sources, KEY).as_deref(),
            Ok(r"C:\Windows\System32\lsass.exe")
        );
        assert_eq!(*sources.calls.borrow(), ["recorded", "open", "system"]);
    }

    #[test]
    fn a_gone_process_skips_the_pid_only_query() {
        let sources = FakeSources::new(
            None,
            Err(ImageLookupFailure::Gone),
            Ok(dos(r"C:\pid-reused-by.exe")),
        );
        assert_eq!(
            lookup_image_in_order(&sources, KEY),
            Err(ImageLookupFailure::Gone)
        );
        assert_eq!(*sources.calls.borrow(), ["recorded", "open"]);

        let recorded = FakeSources::new(
            Some(device(r"\Device\Volume{x}\git.exe")),
            Err(ImageLookupFailure::Gone),
            Err(ImageLookupFailure::Unavailable),
        );
        assert_eq!(
            lookup_image_in_order(&recorded, KEY).as_deref(),
            Ok(r"\Device\Volume{x}\git.exe"),
            "a recorded device path beats the unknown identity"
        );
    }

    #[test]
    fn when_every_source_fails_the_open_failure_is_reported() {
        let sources = FakeSources::new(None, Err(DENIED), Err(ImageLookupFailure::Unavailable));
        assert_eq!(lookup_image_in_order(&sources, KEY), Err(DENIED));

        let exited = FakeSources::new(None, Err(DENIED), Err(ImageLookupFailure::Gone));
        assert_eq!(
            lookup_image_in_order(&exited, KEY),
            Err(ImageLookupFailure::Gone),
            "the system query noticing the exit ends the retries"
        );
    }

    #[test]
    fn the_system_query_names_the_current_process() {
        let pid = std::process::id();
        let nt_path = system_process_image(pid).expect("own image name");
        assert!(nt_path.starts_with(r"\Device\"), "{nt_path}");
        let own = Win32ProcessInfo.image_path(pid).expect("own Win32 path");
        assert_eq!(
            Win32ProcessInfo
                .system_query(pid)
                .map(|image| image.as_str().to_ascii_lowercase()),
            Ok(own.to_ascii_lowercase()),
            "the converted NT path equals the QueryFullProcessImageNameW path"
        );
    }

    #[test]
    fn the_system_query_reports_a_missing_pid_as_gone() {
        // Pids are multiples of 4, so this one never exists.
        assert_eq!(
            system_process_image(0xFFFF_FFF1),
            Err(ImageLookupFailure::Gone)
        );
        assert_eq!(
            system_process_image(0),
            Err(ImageLookupFailure::Unavailable)
        );
    }
}
