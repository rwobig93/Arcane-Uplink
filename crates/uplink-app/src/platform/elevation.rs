//! Process elevation query and UAC relaunch.

use std::fmt;

/// Win32 `ERROR_CANCELLED`: the user dismissed the UAC prompt.
const ERROR_CANCELLED: u32 = 1223;

/// Why an elevated relaunch did not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    /// The user declined the UAC prompt.
    Cancelled,
    /// Elevation is not supported here, or the launch failed.
    Failed(String),
}

impl fmt::Display for ElevationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("elevation was cancelled"),
            Self::Failed(reason) => write!(f, "elevation failed: {reason}"),
        }
    }
}

impl std::error::Error for ElevationError {}

impl ElevationError {
    /// Maps a Win32 error code from the launch call.
    pub fn from_win32(code: u32, message: impl Into<String>) -> Self {
        if code == ERROR_CANCELLED {
            Self::Cancelled
        } else {
            Self::Failed(message.into())
        }
    }
}

/// The process started by [`Elevation::relaunch_elevated`].
#[derive(Debug)]
pub struct ElevatedChild {
    pid: Option<u32>,
    #[cfg(windows)]
    process: Option<std::os::windows::io::OwnedHandle>,
}

impl ElevatedChild {
    /// A child known only by its pid (or not at all); it counts as running.
    pub fn untracked(pid: Option<u32>) -> Self {
        Self {
            pid,
            #[cfg(windows)]
            process: None,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Whether the child is still running; `true` when it cannot be observed.
    pub fn is_running(&self) -> bool {
        #[cfg(windows)]
        if let Some(process) = &self.process {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
            use windows::Win32::System::Threading::WaitForSingleObject;

            // SAFETY: the handle is owned by `self` and open for the duration of the call.
            let state = unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) };
            return state == WAIT_TIMEOUT;
        }
        true
    }
}

/// Elevation queries and the elevated relaunch entry point.
pub struct Elevation;

impl Elevation {
    /// Whether elevated relaunch exists on this platform.
    pub const fn can_relaunch() -> bool {
        cfg!(windows)
    }

    /// Quotes one argument per the `CommandLineToArgvW` rules.
    pub fn quote_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
            return arg.to_owned();
        }
        let mut out = String::from('"');
        let mut backslashes = 0usize;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.extend(std::iter::repeat_n('\\', backslashes));
                    out.push(c);
                    backslashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
        out
    }

    /// Joins arguments into a single parameter string.
    pub fn join_args(args: &[String]) -> String {
        args.iter()
            .map(|a| Self::quote_arg(a))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(windows)]
impl Elevation {
    /// Whether the process token is elevated.
    pub fn is_elevated() -> bool {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

        let mut token = HANDLE::default();
        // SAFETY: `token` is a valid out pointer; the handle is closed below.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION::default();
            let mut returned = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elevation.TokenIsElevated != 0
        }
    }

    /// Starts this executable elevated through UAC with `args`; does not exit. Blocks until the
    /// prompt has been answered.
    pub fn relaunch_elevated(args: &[String]) -> Result<ElevatedChild, ElevationError> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use widestring::U16CString;
        use windows::core::PCWSTR;
        use windows::Win32::System::Threading::GetProcessId;
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let exe = std::env::current_exe().map_err(|e| ElevationError::Failed(e.to_string()))?;
        let to_wide =
            |s: &str| U16CString::from_str(s).map_err(|e| ElevationError::Failed(e.to_string()));
        let verb = to_wide("runas")?;
        let file = to_wide(&exe.to_string_lossy())?;
        let params = to_wide(&Self::join_args(args))?;

        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: `info` and the wide strings it points to outlive the call.
        unsafe { ShellExecuteExW(&mut info) }.map_err(|e| {
            let hr = e.code().0 as u32;
            // HRESULT_FROM_WIN32 keeps the Win32 code in the low 16 bits.
            let code = if hr >> 16 == 0x8007 { hr & 0xFFFF } else { hr };
            ElevationError::from_win32(code, e.message())
        })?;
        if info.hProcess.is_invalid() {
            return Ok(ElevatedChild::untracked(None));
        }
        // SAFETY: SEE_MASK_NOCLOSEPROCESS hands the process handle to the caller.
        let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) };
        // SAFETY: `process` is a valid process handle.
        let pid = unsafe { GetProcessId(info.hProcess) };
        Ok(ElevatedChild {
            pid: (pid != 0).then_some(pid),
            process: Some(process),
        })
    }
}

#[cfg(not(windows))]
impl Elevation {
    /// Elevation is never assumed off Windows.
    pub fn is_elevated() -> bool {
        false
    }

    /// Unsupported off Windows.
    pub fn relaunch_elevated(_args: &[String]) -> Result<ElevatedChild, ElevationError> {
        Err(ElevationError::Failed(
            "elevated relaunch is not supported on this platform".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_args_are_unquoted() {
        assert_eq!(Elevation::quote_arg("settings"), "settings");
    }

    #[test]
    fn spaces_and_empty_are_quoted() {
        assert_eq!(Elevation::quote_arg("my route"), "\"my route\"");
        assert_eq!(Elevation::quote_arg(""), "\"\"");
    }

    #[test]
    fn quotes_and_trailing_backslashes_are_escaped() {
        assert_eq!(Elevation::quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(Elevation::quote_arg(r"C:\My Dir\"), r#""C:\My Dir\\""#);
    }

    #[test]
    fn join_args_separates_with_spaces() {
        let args = vec!["--route".to_owned(), "my route".to_owned()];
        assert_eq!(Elevation::join_args(&args), "--route \"my route\"");
    }

    #[test]
    fn cancelled_code_maps_to_cancelled() {
        assert_eq!(
            ElevationError::from_win32(1223, "x"),
            ElevationError::Cancelled
        );
        assert_eq!(
            ElevationError::from_win32(5, "denied"),
            ElevationError::Failed("denied".into())
        );
    }

    #[test]
    fn an_untracked_child_counts_as_running() {
        let child = ElevatedChild::untracked(Some(42));
        assert_eq!(child.pid(), Some(42));
        assert!(child.is_running());
    }

    #[cfg(windows)]
    #[test]
    fn a_tracked_child_stops_running_once_it_exits() {
        let spawned = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .expect("spawn");
        let pid = spawned.id();
        let child = ElevatedChild {
            pid: Some(pid),
            process: Some(spawned.into()),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while child.is_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!child.is_running());
    }

    #[test]
    fn can_relaunch_matches_platform() {
        assert_eq!(Elevation::can_relaunch(), cfg!(windows));
    }
}
