//! UI relaunch across a Windows update install (item 12-3).
//!
//! The update installer stops the agent and replaces the UI, and every UI
//! exits (or is killed by the NSIS template) while it runs. So before the
//! agent announces `Installing` it records which interactive sessions had
//! the *installed* UI running in a [`RelaunchMarker`] inside the secured
//! staging directory; the new agent consumes it on service start and starts
//! the UI again in those sessions as the session's user
//! (`WTSQueryUserToken` + `CreateProcessAsUserW`).
//!
//! Trust rules:
//! - The marker carries session ids and user SIDs only - never a path. The
//!   only executable ever launched is [`UiRelauncher::ui_exe`], derived from
//!   the running agent's own install directory and re-validated per launch.
//! - A session is relaunched only if the same user is still logged on there
//!   and no UI already runs in it; no recorded session = no relaunch (login
//!   autostart applies).
//! - The marker is deleted as soon as it is read, valid or not, so a crash
//!   loop cannot relaunch repeatedly; one older than [`MARKER_MAX_AGE`] is
//!   ignored.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uplink_proto::query::UnixMs;

/// Marker file inside the staging directory.
pub const MARKER_FILE_NAME: &str = "relaunch.json";
/// A marker older than this is ignored (the install evidently did not
/// complete promptly; the user has had time to start the UI themselves).
pub const MARKER_MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// Clock skew tolerated for a marker "from the future".
const MARKER_FUTURE_SKEW: Duration = Duration::from_secs(5 * 60);
const MARKER_MAX_BYTES: u64 = 16 * 1024;
const MARKER_SCHEMA: u32 = 1;
const MAX_SESSIONS: usize = 64;
/// The Tauri main binary (no `mainBinaryName` override, so the cargo bin
/// name `uplink-ui`), installed next to the agent sidecar in `$INSTDIR`.
pub const UI_EXE_NAME: &str = "uplink-ui.exe";

/// One interactive session that had the UI running, and its user.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiSession {
    pub session_id: u32,
    pub user_sid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelaunchMarker {
    schema: u32,
    created_unix_ms: UnixMs,
    from_version: String,
    to_version: String,
    sessions: Vec<UiSession>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MarkerError {
    #[error("no relaunch marker")]
    Missing,
    #[error("reading the relaunch marker failed: {0}")]
    Io(String),
    #[error("relaunch marker is not a regular file")]
    NotAFile,
    #[error("relaunch marker exceeds {MARKER_MAX_BYTES} bytes")]
    TooLarge,
    #[error("relaunch marker is malformed: {0}")]
    Malformed(String),
    #[error("relaunch marker schema {0} is not supported")]
    UnsupportedSchema(u32),
    #[error("relaunch marker is {age_secs} s old (limit {} s)", MARKER_MAX_AGE.as_secs())]
    Expired { age_secs: i64 },
    #[error("relaunch marker is dated in the future")]
    FromTheFuture,
    #[error("relaunch marker names an invalid session: {0}")]
    InvalidSession(String),
}

fn io_error(err: io::Error) -> MarkerError {
    MarkerError::Io(err.to_string())
}

/// `S-1-<revision/authority>-<sub>...`: digits and dashes only, bounded.
pub fn is_valid_sid(sid: &str) -> bool {
    sid.len() <= 184
        && sid.strip_prefix("S-1-").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .split('-')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        })
}

impl RelaunchMarker {
    /// Sessions are sorted and de-duplicated.
    pub fn new(
        created_unix_ms: UnixMs,
        from_version: &semver::Version,
        to_version: &semver::Version,
        mut sessions: Vec<UiSession>,
    ) -> Self {
        sessions.sort();
        sessions.dedup();
        Self {
            schema: MARKER_SCHEMA,
            created_unix_ms,
            from_version: from_version.to_string(),
            to_version: to_version.to_string(),
            sessions,
        }
    }

    pub fn sessions(&self) -> &[UiSession] {
        &self.sessions
    }

    pub fn to_version(&self) -> &str {
        &self.to_version
    }

    pub fn path(dir: &Path) -> PathBuf {
        dir.join(MARKER_FILE_NAME)
    }

    pub fn validate(&self, now: UnixMs) -> Result<(), MarkerError> {
        if self.schema != MARKER_SCHEMA {
            return Err(MarkerError::UnsupportedSchema(self.schema));
        }
        let age_ms = now.saturating_sub(self.created_unix_ms);
        let max_age_ms = i64::try_from(MARKER_MAX_AGE.as_millis()).unwrap_or(i64::MAX);
        let skew_ms = i64::try_from(MARKER_FUTURE_SKEW.as_millis()).unwrap_or(i64::MAX);
        if age_ms < -skew_ms {
            return Err(MarkerError::FromTheFuture);
        }
        if age_ms > max_age_ms {
            return Err(MarkerError::Expired {
                age_secs: age_ms / 1000,
            });
        }
        if self.sessions.len() > MAX_SESSIONS {
            return Err(MarkerError::InvalidSession(format!(
                "more than {MAX_SESSIONS} sessions"
            )));
        }
        for session in &self.sessions {
            if session.session_id == 0 {
                return Err(MarkerError::InvalidSession(
                    "session 0 is the services session".into(),
                ));
            }
            if !is_valid_sid(&session.user_sid) {
                return Err(MarkerError::InvalidSession(format!(
                    "'{}' is not a SID",
                    session.user_sid
                )));
            }
        }
        Ok(())
    }

    /// Writes atomically (temporary file, then rename over the marker).
    pub fn write(&self, dir: &Path) -> io::Result<PathBuf> {
        let path = Self::path(dir);
        let temp = dir.join(format!(".{MARKER_FILE_NAME}.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        std::fs::write(&temp, bytes)?;
        if let Err(err) = std::fs::rename(&temp, &path) {
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        Ok(path)
    }

    /// Reads, deletes (always, even when invalid) and validates the marker.
    pub fn take(dir: &Path, now: UnixMs) -> Result<Self, MarkerError> {
        let path = Self::path(dir);
        let read = Self::read(&path);
        if !matches!(read, Err(MarkerError::Missing)) {
            if let Err(err) = std::fs::remove_file(&path) {
                tracing::warn!(%err, path = %path.display(), "could not delete the relaunch marker");
            }
        }
        let marker = read?;
        marker.validate(now)?;
        Ok(marker)
    }

    /// Deletes any marker without reading it.
    pub fn discard(dir: &Path) {
        let _ = std::fs::remove_file(Self::path(dir));
    }

    fn read(path: &Path) -> Result<Self, MarkerError> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(MarkerError::Missing),
            Err(err) => return Err(io_error(err)),
        };
        if !meta.file_type().is_file() {
            return Err(MarkerError::NotAFile);
        }
        if meta.len() > MARKER_MAX_BYTES {
            return Err(MarkerError::TooLarge);
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(io_error)?
            .take(MARKER_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.len() as u64 > MARKER_MAX_BYTES {
            return Err(MarkerError::TooLarge);
        }
        serde_json::from_slice(&bytes).map_err(|err| MarkerError::Malformed(err.to_string()))
    }
}

/// One running process as seen by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub session_id: u32,
    pub image_path: PathBuf,
    /// `None` when the token could not be read.
    pub user_sid: Option<String>,
}

/// Process enumeration seam (Toolhelp snapshot in production).
pub trait SystemProcesses: Send + Sync + 'static {
    /// Processes whose executable file name (for example `uplink-ui.exe`)
    /// passes `keep`; processes that cannot be opened are skipped.
    fn list(&self, keep: &dyn Fn(&str) -> bool) -> io::Result<Vec<ProcessInfo>>;
}

/// Interactive session seam (WTS in production).
pub trait InteractiveSessions: Send + Sync + 'static {
    /// SID of the user logged on to `session_id`; `None` when the session is
    /// gone or nobody is logged on.
    fn session_user(&self, session_id: u32) -> Option<String>;

    /// Starts `exe` in `session_id` as that session's user; returns the pid.
    fn launch_as_session_user(&self, session_id: u32, exe: &Path, cwd: &Path) -> io::Result<u32>;
}

/// Path equality as Windows resolves it: case-insensitive, either
/// separator, `\\?\` prefix ignored.
pub fn same_path(a: &Path, b: &Path) -> bool {
    fn normalise(path: &Path) -> String {
        let text = path.to_string_lossy().replace('/', "\\");
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        text.trim_end_matches('\\').to_lowercase()
    }
    normalise(a) == normalise(b)
}

/// Sessions (never session 0) running `ui_exe`, with a known user.
pub fn ui_sessions(processes: &[ProcessInfo], ui_exe: &Path) -> Vec<UiSession> {
    let mut sessions: Vec<UiSession> = processes
        .iter()
        .filter(|p| p.session_id != 0 && same_path(&p.image_path, ui_exe))
        .filter_map(|p| {
            let sid = p.user_sid.as_ref().filter(|sid| is_valid_sid(sid))?;
            Some(UiSession {
                session_id: p.session_id,
                user_sid: sid.clone(),
            })
        })
        .collect();
    sessions.sort();
    sessions.dedup();
    sessions
}

/// What a relaunch did, for the log and tests.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RelaunchReport {
    /// `(session, pid)`.
    pub launched: Vec<(u32, u32)>,
    /// `(session, reason)`.
    pub skipped: Vec<(u32, String)>,
}

pub struct UiRelauncher {
    ui_exe: PathBuf,
    processes: Arc<dyn SystemProcesses>,
    sessions: Arc<dyn InteractiveSessions>,
}

impl UiRelauncher {
    pub fn new(
        ui_exe: PathBuf,
        processes: Arc<dyn SystemProcesses>,
        sessions: Arc<dyn InteractiveSessions>,
    ) -> Self {
        Self {
            ui_exe,
            processes,
            sessions,
        }
    }

    /// The UI installed next to `agent_exe` (the running agent sidecar).
    pub fn installed_ui_exe(agent_exe: &Path) -> Option<PathBuf> {
        agent_exe.parent().map(|dir| dir.join(UI_EXE_NAME))
    }

    pub fn ui_exe(&self) -> &Path {
        &self.ui_exe
    }

    fn ui_processes(&self) -> Vec<ProcessInfo> {
        let keep = |name: &str| name.eq_ignore_ascii_case(UI_EXE_NAME);
        self.processes.list(&keep).unwrap_or_else(|err| {
            tracing::warn!(%err, "listing UI processes failed");
            Vec::new()
        })
    }

    /// Sessions currently running the installed UI.
    pub fn running_ui_sessions(&self) -> Vec<UiSession> {
        ui_sessions(&self.ui_processes(), &self.ui_exe)
    }

    /// The UI exe must be a plain file named [`UI_EXE_NAME`] (no reparse
    /// point); checked right before launching.
    fn validated_ui_exe(&self) -> Result<&Path, String> {
        let named_right = self
            .ui_exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(UI_EXE_NAME));
        if !named_right {
            return Err(format!(
                "{} is not the UI executable",
                self.ui_exe.display()
            ));
        }
        match std::fs::symlink_metadata(&self.ui_exe) {
            Ok(meta) if meta.file_type().is_file() => Ok(&self.ui_exe),
            Ok(_) => Err(format!("{} is not a regular file", self.ui_exe.display())),
            Err(err) => Err(format!("{}: {err}", self.ui_exe.display())),
        }
    }

    /// Relaunches the UI into each recorded session that still belongs to
    /// the same user and has no UI running.
    pub fn relaunch(&self, marker: &RelaunchMarker) -> RelaunchReport {
        let mut report = RelaunchReport::default();
        let exe = match self.validated_ui_exe() {
            Ok(exe) => exe,
            Err(reason) => {
                for session in marker.sessions() {
                    report.skipped.push((session.session_id, reason.clone()));
                }
                return report;
            }
        };
        let cwd = exe.parent().unwrap_or(exe);
        let running = self.running_ui_sessions();
        for session in marker.sessions() {
            let id = session.session_id;
            match self.sessions.session_user(id) {
                None => {
                    report.skipped.push((id, "nobody is logged on".into()));
                    continue;
                }
                Some(sid) if sid != session.user_sid => {
                    report
                        .skipped
                        .push((id, "a different user is logged on".into()));
                    continue;
                }
                Some(_) => {}
            }
            if running.iter().any(|r| r.session_id == id) {
                report
                    .skipped
                    .push((id, "the UI is already running".into()));
                continue;
            }
            match self.sessions.launch_as_session_user(id, exe, cwd) {
                Ok(pid) => report.launched.push((id, pid)),
                Err(err) => report.skipped.push((id, format!("launch failed: {err}"))),
            }
        }
        report
    }

    /// Consumes the marker in `dir` (if any) and relaunches.
    pub fn consume_marker(&self, dir: &Path, now: UnixMs) -> Option<RelaunchReport> {
        let marker = match RelaunchMarker::take(dir, now) {
            Ok(marker) => marker,
            Err(MarkerError::Missing) => return None,
            Err(err) => {
                tracing::warn!(%err, "ignoring the UI relaunch marker");
                return None;
            }
        };
        let report = self.relaunch(&marker);
        tracing::info!(
            to_version = marker.to_version(),
            launched = ?report.launched,
            skipped = ?report.skipped,
            "UI relaunch after update"
        );
        Some(report)
    }
}

#[cfg(windows)]
pub use platform::{ToolhelpProcesses, WtsSessions};

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::RemoteDesktop::{
        ProcessIdToSessionId, WTSActive, WTSConnected, WTSDisconnected, WTSEnumerateSessionsW,
        WTSFreeMemory, WTSQueryUserToken, WTS_SESSION_INFOW,
    };
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
        CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
    };

    use super::{InteractiveSessions, ProcessInfo, SystemProcesses};

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned open by a Win32 call and is
            // closed exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn token_user_sid(token: HANDLE) -> io::Result<String> {
        let mut len = 0u32;
        // SAFETY: size query; fails with ERROR_INSUFFICIENT_BUFFER and sets `len`.
        let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` holds `len` bytes, 8-byte aligned for TOKEN_USER.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            )?;
        }
        // SAFETY: GetTokenInformation(TokenUser) filled a TOKEN_USER.
        let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut text = PWSTR::null();
        // SAFETY: `sid` points into `buf`; `text` is LocalFree'd below.
        unsafe {
            ConvertSidToStringSidW(sid, &mut text)?;
            let result = text.to_string().map_err(io::Error::other);
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            result
        }
    }

    fn describe(pid: u32) -> Option<ProcessInfo> {
        // SAFETY: plain query-limited open; closed by `Handle`.
        let process =
            Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
        let mut buf = vec![0u16; 32 * 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` UTF-16 units.
        unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .ok()?;
        }
        let image_path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize]));
        let mut session_id = 0u32;
        // SAFETY: out-pointer to a local.
        unsafe { ProcessIdToSessionId(pid, &mut session_id) }.ok()?;
        let mut token = HANDLE::default();
        // SAFETY: `process` is open; the token is closed by `Handle`.
        let user_sid = unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) }
            .ok()
            .and_then(|()| {
                let token = Handle(token);
                token_user_sid(token.0).ok()
            });
        Some(ProcessInfo {
            pid,
            session_id,
            image_path,
            user_sid,
        })
    }

    /// Toolhelp process snapshot; image path, session and user per process.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ToolhelpProcesses;

    impl SystemProcesses for ToolhelpProcesses {
        fn list(&self, keep: &dyn Fn(&str) -> bool) -> io::Result<Vec<ProcessInfo>> {
            // SAFETY: snapshot handle closed by `Handle`.
            let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }?);
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = Vec::new();
            // SAFETY: `entry.dwSize` is set as the API requires.
            let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
            while more {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if keep(&name) {
                    if let Some(info) = describe(entry.th32ProcessID) {
                        found.push(info);
                    }
                }
                // SAFETY: as above.
                more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
            }
            Ok(found)
        }
    }

    /// WTS sessions; launching needs LocalSystem (`SE_TCB_NAME` for
    /// `WTSQueryUserToken`).
    #[derive(Debug, Default, Clone, Copy)]
    pub struct WtsSessions;

    impl WtsSessions {
        fn is_live(session_id: u32) -> bool {
            let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
            let mut count = 0u32;
            // SAFETY: WTS allocates `info`; freed with WTSFreeMemory below.
            if unsafe { WTSEnumerateSessionsW(None, 0, 1, &mut info, &mut count) }.is_err() {
                return false;
            }
            // SAFETY: WTS returned `count` entries at `info`.
            let sessions = unsafe { std::slice::from_raw_parts(info, count as usize) };
            let live = sessions.iter().any(|s| {
                s.SessionId == session_id
                    && (s.State == WTSActive
                        || s.State == WTSConnected
                        || s.State == WTSDisconnected)
            });
            // SAFETY: allocated by WTSEnumerateSessionsW.
            unsafe { WTSFreeMemory(info.cast()) };
            live
        }

        fn user_token(session_id: u32) -> io::Result<Handle> {
            let mut token = HANDLE::default();
            // SAFETY: out-pointer; the primary token is closed by `Handle`.
            unsafe { WTSQueryUserToken(session_id, &mut token) }?;
            Ok(Handle(token))
        }
    }

    impl InteractiveSessions for WtsSessions {
        fn session_user(&self, session_id: u32) -> Option<String> {
            if !Self::is_live(session_id) {
                return None;
            }
            let token = Self::user_token(session_id).ok()?;
            token_user_sid(token.0).ok()
        }

        fn launch_as_session_user(
            &self,
            session_id: u32,
            exe: &Path,
            cwd: &Path,
        ) -> io::Result<u32> {
            let token = Self::user_token(session_id)?;
            let mut environment: *mut c_void = std::ptr::null_mut();
            // SAFETY: the block is destroyed below.
            unsafe { CreateEnvironmentBlock(&mut environment, Some(token.0), false) }?;
            let app = wide(exe.as_os_str());
            let mut command_line: Vec<u16> = std::iter::once(u16::from(b'"'))
                .chain(exe.as_os_str().encode_wide())
                .chain([u16::from(b'"'), 0])
                .collect();
            let cwd = wide(cwd.as_os_str());
            let mut desktop = wide(std::ffi::OsStr::new(r"winsta0\default"));
            let startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desktop.as_mut_ptr()),
                ..Default::default()
            };
            let mut info = PROCESS_INFORMATION::default();
            // SAFETY: every string is NUL-terminated and outlives the call;
            // the command line buffer is mutable as the API requires; no
            // handles are inherited.
            let created = unsafe {
                CreateProcessAsUserW(
                    Some(token.0),
                    PCWSTR(app.as_ptr()),
                    Some(PWSTR(command_line.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_UNICODE_ENVIRONMENT,
                    Some(environment.cast_const()),
                    PCWSTR(cwd.as_ptr()),
                    &startup,
                    &mut info,
                )
            };
            // SAFETY: created by CreateEnvironmentBlock above.
            unsafe {
                let _ = DestroyEnvironmentBlock(environment);
            }
            created?;
            drop(Handle(info.hThread));
            drop(Handle(info.hProcess));
            Ok(info.dwProcessId)
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashMap;

    #[derive(Default)]
    pub struct FakeProcesses(pub Mutex<Vec<ProcessInfo>>);

    impl SystemProcesses for FakeProcesses {
        fn list(&self, keep: &dyn Fn(&str) -> bool) -> io::Result<Vec<ProcessInfo>> {
            Ok(self
                .0
                .lock()
                .iter()
                .filter(|p| {
                    p.image_path
                        .file_name()
                        .is_some_and(|name| keep(&name.to_string_lossy()))
                })
                .cloned()
                .collect())
        }
    }

    #[derive(Default)]
    pub struct FakeSessions {
        pub users: Mutex<HashMap<u32, String>>,
        pub launched: Mutex<Vec<(u32, PathBuf, PathBuf)>>,
    }

    impl InteractiveSessions for FakeSessions {
        fn session_user(&self, session_id: u32) -> Option<String> {
            self.users.lock().get(&session_id).cloned()
        }

        fn launch_as_session_user(
            &self,
            session_id: u32,
            exe: &Path,
            cwd: &Path,
        ) -> io::Result<u32> {
            let mut launched = self.launched.lock();
            launched.push((session_id, exe.to_path_buf(), cwd.to_path_buf()));
            Ok(1000 + launched.len() as u32)
        }
    }

    pub fn process(pid: u32, session_id: u32, image: &Path, sid: Option<&str>) -> ProcessInfo {
        ProcessInfo {
            pid,
            session_id,
            image_path: image.to_path_buf(),
            user_sid: sid.map(str::to_string),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    const ALICE: &str = "S-1-5-21-1111111111-2222222222-3333333333-1001";
    const BOB: &str = "S-1-5-21-1111111111-2222222222-3333333333-1002";
    const NOW: UnixMs = 1_800_000_000_000;

    fn v(text: &str) -> semver::Version {
        semver::Version::parse(text).unwrap()
    }

    fn session(id: u32, sid: &str) -> UiSession {
        UiSession {
            session_id: id,
            user_sid: sid.into(),
        }
    }

    fn marker(created: UnixMs, sessions: Vec<UiSession>) -> RelaunchMarker {
        RelaunchMarker::new(created, &v("0.1.0"), &v("0.2.0"), sessions)
    }

    #[test]
    fn a_marker_round_trips_and_is_deleted_once_read() {
        let dir = tempfile::tempdir().unwrap();
        let written = marker(
            NOW,
            vec![session(2, BOB), session(1, ALICE), session(2, BOB)],
        );
        assert_eq!(written.sessions(), &[session(1, ALICE), session(2, BOB)]);
        written.write(dir.path()).unwrap();
        let read = RelaunchMarker::take(dir.path(), NOW + 1_000).unwrap();
        assert_eq!(read, written);
        assert!(!RelaunchMarker::path(dir.path()).exists(), "consumed once");
        assert_eq!(
            RelaunchMarker::take(dir.path(), NOW),
            Err(MarkerError::Missing)
        );
        // Only the marker itself is left behind by `write`, no temp files.
        written.write(dir.path()).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn stale_or_future_markers_are_ignored_but_still_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let hour = i64::try_from(MARKER_MAX_AGE.as_millis()).unwrap();
        marker(NOW, vec![session(1, ALICE)])
            .write(dir.path())
            .unwrap();
        assert_eq!(
            RelaunchMarker::take(dir.path(), NOW + hour + 1_000),
            Err(MarkerError::Expired { age_secs: 3601 })
        );
        assert!(!RelaunchMarker::path(dir.path()).exists());

        // Exactly one hour is still accepted.
        marker(NOW, vec![session(1, ALICE)])
            .write(dir.path())
            .unwrap();
        assert!(RelaunchMarker::take(dir.path(), NOW + hour).is_ok());

        marker(NOW + 10 * 60 * 1000, vec![session(1, ALICE)])
            .write(dir.path())
            .unwrap();
        assert_eq!(
            RelaunchMarker::take(dir.path(), NOW),
            Err(MarkerError::FromTheFuture)
        );
        assert!(!RelaunchMarker::path(dir.path()).exists());
    }

    #[test]
    fn markers_with_paths_bad_sessions_or_junk_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = RelaunchMarker::path(dir.path());
        let good = serde_json::to_value(marker(NOW, vec![session(1, ALICE)])).unwrap();

        let mut with_path = good.clone();
        with_path["ui_exe"] = r"C:\Users\Public\evil.exe".into();
        let mut session_path = good.clone();
        session_path["sessions"][0]["exe"] = r"C:\evil.exe".into();
        let mut session_zero = good.clone();
        session_zero["sessions"][0]["session_id"] = 0.into();
        let mut bad_sid = good.clone();
        bad_sid["sessions"][0]["user_sid"] = r"..\..\x".into();
        let mut schema = good.clone();
        schema["schema"] = 2.into();
        let mut many = good.clone();
        many["sessions"] = (1..=65)
            .map(|id| serde_json::json!({ "session_id": id, "user_sid": ALICE }))
            .collect::<Vec<_>>()
            .into();

        type Expect = fn(&MarkerError) -> bool;
        let cases: Vec<(Vec<u8>, Expect)> = vec![
            (with_path.to_string().into_bytes(), |e| {
                matches!(e, MarkerError::Malformed(_))
            }),
            (session_path.to_string().into_bytes(), |e| {
                matches!(e, MarkerError::Malformed(_))
            }),
            (session_zero.to_string().into_bytes(), |e| {
                matches!(e, MarkerError::InvalidSession(_))
            }),
            (bad_sid.to_string().into_bytes(), |e| {
                matches!(e, MarkerError::InvalidSession(_))
            }),
            (schema.to_string().into_bytes(), |e| {
                *e == MarkerError::UnsupportedSchema(2)
            }),
            (many.to_string().into_bytes(), |e| {
                matches!(e, MarkerError::InvalidSession(_))
            }),
            (b"not json".to_vec(), |e| {
                matches!(e, MarkerError::Malformed(_))
            }),
            (vec![b' '; 17 * 1024], |e| *e == MarkerError::TooLarge),
        ];
        for (bytes, expected) in cases {
            std::fs::write(&path, &bytes).unwrap();
            let err = RelaunchMarker::take(dir.path(), NOW).unwrap_err();
            assert!(expected(&err), "unexpected {err:?}");
            assert!(!path.exists(), "an invalid marker is deleted too");
        }

        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            RelaunchMarker::take(dir.path(), NOW),
            Err(MarkerError::NotAFile)
        );
    }

    #[test]
    fn sids_are_digits_and_dashes_only() {
        assert!(is_valid_sid(ALICE));
        assert!(is_valid_sid("S-1-5-18"));
        for bad in [
            "",
            "S-1-",
            "S-1-5--18",
            "S-1-5-18-",
            "s-1-5-18",
            "S-1-5-x",
            "C:\\x",
        ] {
            assert!(!is_valid_sid(bad), "{bad}");
        }
    }

    #[test]
    fn only_sessions_running_the_installed_ui_are_recorded() {
        let ui = PathBuf::from(r"C:\Program Files\Arcane Uplink\uplink-ui.exe");
        let processes = vec![
            process(10, 1, &ui, Some(ALICE)),
            // Same UI, different spelling of the same path.
            process(
                11,
                1,
                Path::new(r"\\?\c:\program files\arcane uplink\UPLINK-UI.EXE"),
                Some(ALICE),
            ),
            process(12, 2, &ui, Some(BOB)),
            // A dev build elsewhere does not count.
            process(
                13,
                3,
                Path::new(r"C:\src\target\debug\uplink-ui.exe"),
                Some(ALICE),
            ),
            // Session 0 never counts, nor an unreadable token.
            process(14, 0, &ui, Some("S-1-5-18")),
            process(15, 4, &ui, None),
        ];
        assert_eq!(
            ui_sessions(&processes, &ui),
            vec![session(1, ALICE), session(2, BOB)]
        );
    }

    fn relauncher(ui: &Path) -> (Arc<FakeProcesses>, Arc<FakeSessions>, UiRelauncher) {
        let processes = Arc::new(FakeProcesses::default());
        let sessions = Arc::new(FakeSessions::default());
        let relauncher = UiRelauncher::new(ui.to_path_buf(), processes.clone(), sessions.clone());
        (processes, sessions, relauncher)
    }

    #[test]
    fn relaunch_only_the_installed_ui_for_the_same_user_where_none_runs() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join(UI_EXE_NAME);
        std::fs::write(&ui, b"ui").unwrap();
        let (processes, sessions, relauncher) = relauncher(&ui);
        sessions.users.lock().extend([
            (1, ALICE.to_string()),
            (2, ALICE.to_string()), // Bob logged off, Alice took session 2.
            (4, BOB.to_string()),
        ]);
        processes.0.lock().push(process(40, 4, &ui, Some(BOB)));

        let marker = marker(
            NOW,
            vec![
                session(1, ALICE),
                session(2, BOB),
                session(3, ALICE),
                session(4, BOB),
            ],
        );
        marker.write(dir.path()).unwrap();
        let report = relauncher.consume_marker(dir.path(), NOW).unwrap();

        assert_eq!(report.launched, vec![(1, 1001)]);
        assert_eq!(
            report.skipped,
            vec![
                (2, "a different user is logged on".to_string()),
                (3, "nobody is logged on".to_string()),
                (4, "the UI is already running".to_string()),
            ]
        );
        assert_eq!(
            *sessions.launched.lock(),
            vec![(1, ui.clone(), dir.path().to_path_buf())]
        );
        assert!(
            relauncher.consume_marker(dir.path(), NOW).is_none(),
            "consumed"
        );
    }

    #[test]
    fn no_marker_or_no_installed_ui_launches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ui = dir.path().join(UI_EXE_NAME);
        let (_processes, sessions, relauncher) = relauncher(&ui);
        sessions.users.lock().insert(1, ALICE.into());
        assert!(relauncher.consume_marker(dir.path(), NOW).is_none());

        // Marker present but the UI exe is missing (or a directory).
        let marker = marker(NOW, vec![session(1, ALICE)]);
        let report = relauncher.relaunch(&marker);
        assert!(report.launched.is_empty());
        assert_eq!(report.skipped.len(), 1);
        std::fs::create_dir(&ui).unwrap();
        assert!(relauncher.relaunch(&marker).launched.is_empty());

        // A file with another name is never launched either.
        let other = dir.path().join("other.exe");
        std::fs::write(&other, b"x").unwrap();
        let (_p, sessions, relauncher) = super::tests::relauncher(&other);
        sessions.users.lock().insert(1, ALICE.into());
        assert!(relauncher.relaunch(&marker).launched.is_empty());
        assert!(sessions.launched.lock().is_empty());
    }

    #[test]
    fn the_ui_lives_next_to_the_agent_sidecar() {
        let agent =
            Path::new(r"C:\Program Files\Arcane Uplink\uplink-agent-x86_64-pc-windows-msvc.exe");
        assert_eq!(
            UiRelauncher::installed_ui_exe(agent).unwrap(),
            PathBuf::from(r"C:\Program Files\Arcane Uplink\uplink-ui.exe")
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_toolhelp_snapshot_sees_this_test_process() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_string();
        let found = ToolhelpProcesses
            .list(&|candidate| candidate.eq_ignore_ascii_case(&name))
            .unwrap();
        let mine = found
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("own process listed");
        assert!(same_path(&mine.image_path, &me), "{:?}", mine.image_path);
        assert_eq!(
            mine.user_sid.as_deref(),
            Some(
                uplink_proto::transport::windows::current_process_user_sid()
                    .unwrap()
                    .as_str()
            )
        );
    }
}
