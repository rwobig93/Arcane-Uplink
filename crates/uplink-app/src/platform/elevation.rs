//! Process elevation query, UAC relaunch and elevated launches of other programs.

use std::fmt;
use std::path::{Path, PathBuf};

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

/// The process started by [`Elevation::run_elevated`] or [`Elevation::relaunch_elevated`].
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

    /// Blocks until the child exits and returns its exit code; `None` when it cannot be
    /// observed. Call it from a worker thread, never the UI thread.
    pub fn wait(self) -> Option<u32> {
        #[cfg(windows)]
        if let Some(process) = &self.process {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::{
                GetExitCodeProcess, WaitForSingleObject, INFINITE,
            };

            let handle = HANDLE(process.as_raw_handle());
            // SAFETY: the handle is owned by `self` and open for the duration of both calls.
            if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            // SAFETY: as above; `code` is a valid out pointer.
            return unsafe { GetExitCodeProcess(handle, &mut code) }
                .ok()
                .map(|()| code);
        }
        None
    }
}

/// What running Arcane Uplink as administrator means for the signed-in user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminAccess {
    /// Not Windows: the agent asks for administrator rights per action through polkit instead.
    Unsupported,
    /// A standard user: elevating would run the app as a different account, with its own
    /// preferences and single-instance guard.
    Standard,
    /// An administrator running unelevated; elevating shows a UAC consent prompt.
    Administrator,
    /// This process already has administrator rights.
    Elevated,
}

impl AdminAccess {
    pub fn current() -> Self {
        #[cfg(windows)]
        {
            let limited_admin = ProcessToken::open().is_ok_and(|token| token.is_limited_admin());
            Self::classify(
                true,
                Elevation::is_elevated() || token::administrators_enabled(),
                limited_admin,
            )
        }
        #[cfg(not(windows))]
        {
            Self::classify(false, Elevation::is_elevated(), false)
        }
    }

    /// `admin_rights`: the token is elevated or has the Administrators group enabled.
    /// `limited_admin`: the token is the filtered half of an administrator's UAC split token.
    pub fn classify(windows: bool, admin_rights: bool, limited_admin: bool) -> Self {
        match (windows, admin_rights, limited_admin) {
            (false, _, _) => Self::Unsupported,
            (true, true, _) => Self::Elevated,
            (true, false, true) => Self::Administrator,
            (true, false, false) => Self::Standard,
        }
    }

    /// Whether Settings offers "Always run as administrator".
    pub fn offers_run_elevated(self) -> bool {
        matches!(self, Self::Administrator | Self::Elevated)
    }
}

/// A program to start elevated, with its arguments and window visibility.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedLaunch {
    program: PathBuf,
    args: Vec<String>,
    visible: bool,
}

impl ElevatedLaunch {
    pub fn new(program: impl Into<PathBuf>, args: &[String]) -> Self {
        Self {
            program: program.into(),
            args: args.to_vec(),
            visible: true,
        }
    }

    /// This executable with `args`, as [`Elevation::relaunch_elevated`] starts it.
    pub fn relaunch(args: &[String]) -> std::io::Result<Self> {
        Ok(Self::new(std::env::current_exe()?, args))
    }

    /// Starts the program without showing its window.
    pub fn hidden(mut self) -> Self {
        self.visible = false;
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The quoted parameter string passed to the program.
    pub fn parameters(&self) -> String {
        Elevation::join_args(&self.args)
    }

    pub fn visible(&self) -> bool {
        self.visible
    }
}

/// Elevation queries and the elevated launch entry points.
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
mod token {
    use std::io;

    use windows::core::BOOL;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, GetTokenInformation, TokenElevation,
        TokenElevationType, TokenElevationTypeLimited, TokenOwner, TokenUser, WinBuiltinAdministratorsSid,
        PSID, SECURITY_MAX_SID_SIZE, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE,
        TOKEN_INFORMATION_CLASS, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// The query-access token of the current process, closed on drop.
    pub struct ProcessToken(HANDLE);

    impl ProcessToken {
        pub fn open() -> io::Result<Self> {
            let mut token = HANDLE::default();
            // SAFETY: `token` is a valid out pointer; the handle is closed on drop.
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
                .map_err(io::Error::other)?;
            Ok(Self(token))
        }

        /// Reads a fixed-size token information class.
        fn query<T: Default>(&self, class: TOKEN_INFORMATION_CLASS) -> Option<T> {
            let mut value = T::default();
            let mut returned = 0u32;
            // SAFETY: `value` is a writable `T` of the size passed.
            unsafe {
                GetTokenInformation(
                    self.0,
                    class,
                    Some((&mut value as *mut T).cast()),
                    std::mem::size_of::<T>() as u32,
                    &mut returned,
                )
            }
            .ok()
            .map(|()| value)
        }

        pub fn is_elevated(&self) -> bool {
            self.query::<TOKEN_ELEVATION>(TokenElevation)
                .is_some_and(|e| e.TokenIsElevated != 0)
        }

        /// Whether this is the limited token of an administrator under UAC.
        pub fn is_limited_admin(&self) -> bool {
            self.query::<TOKEN_ELEVATION_TYPE>(TokenElevationType)
                .is_some_and(|kind| kind == TokenElevationTypeLimited)
        }

        /// The SID of the token's user in string form.
        pub fn user_sid(&self) -> io::Result<String> {
            self.sid_of(TokenUser, |buffer| {
                // SAFETY: the buffer holds a TOKEN_USER whose SID points into the same buffer.
                unsafe { buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned() }
                    .User
                    .Sid
            })
        }

        /// The SID the token gives to objects it creates (for an elevated administrator this
        /// is the Administrators group, not the user), in string form.
        pub fn default_owner_sid(&self) -> io::Result<String> {
            self.sid_of(TokenOwner, |buffer| {
                // SAFETY: the buffer holds a TOKEN_OWNER whose SID points into the same buffer.
                unsafe { buffer.as_ptr().cast::<TOKEN_OWNER>().read_unaligned() }.Owner
            })
        }

        /// Reads a variable-size token information class and converts the SID `pick` finds in it.
        fn sid_of(
            &self,
            class: TOKEN_INFORMATION_CLASS,
            pick: impl Fn(&[u8]) -> PSID,
        ) -> io::Result<String> {
            let mut len = 0u32;
            // SAFETY: a null buffer asks for the required size.
            unsafe {
                let _ = GetTokenInformation(self.0, class, None, 0, &mut len);
            }
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0u8; len as usize];
            // SAFETY: `buffer` holds `len` writable bytes.
            unsafe {
                GetTokenInformation(
                    self.0,
                    class,
                    Some(buffer.as_mut_ptr().cast()),
                    len,
                    &mut len,
                )
            }
            .map_err(io::Error::other)?;
            sid_string(pick(&buffer))
        }
    }

    impl Drop for ProcessToken {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `open` and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// The string form of `sid`, which the caller keeps valid for the call.
    pub fn sid_string(sid: PSID) -> io::Result<String> {
        let mut text = windows::core::PWSTR::null();
        // SAFETY: the caller keeps `sid` valid for the call.
        unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(io::Error::other)?;
        // SAFETY: on success `text` is a LocalAlloc'd, nul-terminated string.
        let value = unsafe { text.to_string() }.map_err(io::Error::other);
        // SAFETY: `text` was allocated by ConvertSidToStringSidW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        value
    }

    /// Whether the Administrators group is enabled in this thread's effective token; it is
    /// deny-only in the filtered token of a UAC split administrator.
    pub fn administrators_enabled() -> bool {
        let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut size = SECURITY_MAX_SID_SIZE;
        let mut member = BOOL(0);
        // SAFETY: `sid` holds `size` writable bytes; a `None` token checks the caller's own.
        let checked = unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                None,
                Some(PSID(sid.as_mut_ptr().cast())),
                &mut size,
            )
            .and_then(|()| CheckTokenMembership(None, PSID(sid.as_mut_ptr().cast()), &mut member))
        };
        checked.is_ok() && member.as_bool()
    }
}

#[cfg(windows)]
pub use token::{sid_string, ProcessToken};

/// COM initialised as a single-threaded apartment on the current thread, which
/// `ShellExecuteExW` needs on a thread that did not initialise it already.
#[cfg(windows)]
pub(crate) struct ComApartment(bool);

#[cfg(windows)]
impl ComApartment {
    pub(crate) fn enter() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

        // SAFETY: balanced by `CoUninitialize` in `drop` only when this call succeeded; a
        // thread already in another apartment mode fails and is left as it was.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

#[cfg(windows)]
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs the successful `CoInitializeEx` in `enter` on this thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
impl Elevation {
    /// Whether the process token is elevated.
    pub fn is_elevated() -> bool {
        ProcessToken::open().is_ok_and(|token| token.is_elevated())
    }

    /// The SID of the user this process runs as, from its token rather than the environment.
    pub fn current_user_sid() -> std::io::Result<String> {
        ProcessToken::open()?.user_sid()
    }

    /// The SID that owns the objects this process creates, from its token.
    pub fn current_default_owner_sid() -> std::io::Result<String> {
        ProcessToken::open()?.default_owner_sid()
    }

    /// Starts this executable elevated through UAC with `args`; does not exit. Blocks until the
    /// prompt has been answered, so call it from a worker thread, never the UI thread.
    pub fn relaunch_elevated(args: &[String]) -> Result<ElevatedChild, ElevationError> {
        let launch =
            ElevatedLaunch::relaunch(args).map_err(|e| ElevationError::Failed(e.to_string()))?;
        Self::run_elevated(&launch)
    }

    /// Starts `launch` elevated through UAC. Blocks until the prompt has been answered, so call
    /// it from a worker thread, never the UI thread.
    pub fn run_elevated(launch: &ElevatedLaunch) -> Result<ElevatedChild, ElevationError> {
        let _com = ComApartment::enter();
        Self::shell_execute_runas(launch)
    }

    fn shell_execute_runas(launch: &ElevatedLaunch) -> Result<ElevatedChild, ElevationError> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use widestring::U16CString;
        use windows::core::PCWSTR;
        use windows::Win32::System::Threading::GetProcessId;
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

        let to_wide =
            |s: &str| U16CString::from_str(s).map_err(|e| ElevationError::Failed(e.to_string()));
        let verb = to_wide("runas")?;
        let file = to_wide(&launch.program().to_string_lossy())?;
        let params = to_wide(&launch.parameters())?;
        let show = if launch.visible() {
            SW_SHOWNORMAL
        } else {
            SW_HIDE
        };

        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: show.0,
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

    /// Unsupported off Windows.
    pub fn run_elevated(_launch: &ElevatedLaunch) -> Result<ElevatedChild, ElevationError> {
        Err(ElevationError::Failed(
            "elevated launch is not supported on this platform".into(),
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
    fn a_launch_quotes_its_arguments_and_shows_by_default() {
        let args = vec!["-install".to_owned(), r"C:\My Dir\".to_owned()];
        let launch = ElevatedLaunch::new(r"C:\Program Files\App\setup.exe", &args);
        assert_eq!(
            launch.program(),
            Path::new(r"C:\Program Files\App\setup.exe")
        );
        assert_eq!(launch.parameters(), r#"-install "C:\My Dir\\""#);
        assert!(launch.visible());
        assert!(!launch.hidden().visible());
    }

    #[test]
    fn the_relaunch_wrapper_targets_this_executable() {
        let args = vec!["--route".to_owned(), "my route".to_owned()];
        let launch = ElevatedLaunch::relaunch(&args).expect("current exe");
        assert_eq!(launch.program(), std::env::current_exe().unwrap());
        assert_eq!(launch.parameters(), Elevation::join_args(&args));
        assert!(launch.visible());
    }

    #[test]
    fn an_untracked_child_has_no_exit_code() {
        assert_eq!(ElevatedChild::untracked(Some(7)).wait(), None);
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

    #[cfg(windows)]
    #[test]
    fn waiting_on_a_tracked_child_returns_its_exit_code() {
        let spawned = std::process::Command::new("cmd")
            .args(["/C", "exit 3010"])
            .spawn()
            .expect("spawn");
        let child = ElevatedChild {
            pid: Some(spawned.id()),
            process: Some(spawned.into()),
        };
        assert_eq!(child.wait(), Some(3010));
    }

    #[test]
    fn admin_access_follows_the_platform_and_the_token() {
        use AdminAccess::*;
        assert_eq!(AdminAccess::classify(false, true, true), Unsupported);
        assert_eq!(AdminAccess::classify(false, false, false), Unsupported);
        assert_eq!(AdminAccess::classify(true, true, false), Elevated);
        assert_eq!(AdminAccess::classify(true, true, true), Elevated);
        assert_eq!(AdminAccess::classify(true, false, true), Administrator);
        assert_eq!(AdminAccess::classify(true, false, false), Standard);
        let offered: Vec<_> = [Unsupported, Standard, Administrator, Elevated]
            .into_iter()
            .filter(|a| a.offers_run_elevated())
            .collect();
        assert_eq!(offered, [Administrator, Elevated]);
        #[cfg(not(windows))]
        assert_eq!(AdminAccess::current(), Unsupported);
    }

    #[cfg(windows)]
    #[test]
    fn user_sid_is_a_well_formed_sid_and_is_stable() {
        let sid = Elevation::current_user_sid().expect("sid");
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert!(
            sid[4..].chars().all(|c| c.is_ascii_digit() || c == '-'),
            "{sid}"
        );
        assert_eq!(Elevation::current_user_sid().expect("stable"), sid);
    }

    #[test]
    fn can_relaunch_matches_platform() {
        assert_eq!(Elevation::can_relaunch(), cfg!(windows));
    }
}
