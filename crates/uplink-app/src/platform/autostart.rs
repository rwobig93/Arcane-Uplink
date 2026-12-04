//! Platform integration: launch at sign-in. The per-user entry (the Run key on Windows) starts
//! the app with `--autostart`, which keeps the main window in the tray.
//!
//! On Windows, with "Always run as administrator" on, a Task Scheduler task replaces that entry:
//! Windows never elevates a Run key or Startup folder launch, while a task with a logon trigger
//! and the highest available run level starts the app elevated without a UAC prompt. Creating or
//! deleting the task needs an elevated process; [`LoginPlan`] decides which changes can happen
//! now and which wait for one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use auto_launch::{AutoLaunch, AutoLaunchBuilder};

use crate::platform::elevation::Elevation;
use crate::shell::startup::{AdminAccess, AUTOSTART_ARG};

const APP_NAME: &str = "Arcane Uplink";

#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    #[error("cannot resolve the executable path: {0}")]
    Path(#[from] std::io::Error),
    #[error("autostart: {0}")]
    Platform(#[from] auto_launch::Error),
    #[error("executable path is not valid UTF-8")]
    NotUtf8,
    #[error("sign-in task: {0}")]
    Task(String),
}

/// Enable, disable and query the login entry for the running executable.
pub struct Autostart {
    entry: AutoLaunch,
}

impl Autostart {
    pub fn new() -> Result<Self, AutostartError> {
        let exe = std::env::current_exe()?;
        let path = exe.to_str().ok_or(AutostartError::NotUtf8)?;
        let entry = AutoLaunchBuilder::new()
            .set_app_name(APP_NAME)
            .set_app_path(path)
            .set_args(&[AUTOSTART_ARG])
            .build()?;
        Ok(Self { entry })
    }

    pub fn is_enabled(&self) -> Result<bool, AutostartError> {
        Ok(self.entry.is_enabled()?)
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), AutostartError> {
        if enabled {
            self.entry.enable()?;
        } else {
            self.entry.disable()?;
        }
        Ok(())
    }
}

/// How the app starts at sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMechanism {
    /// The per-user login entry; the app starts unelevated.
    RunEntry,
    /// The sign-in task; the app starts elevated without a prompt.
    ElevatedTask,
}

impl LoginMechanism {
    /// The sign-in task only with "Always run as administrator" on, for a Windows administrator.
    pub fn for_setting(run_elevated: bool, admin: AdminAccess) -> Self {
        if run_elevated && admin.offers_run_elevated() {
            Self::ElevatedTask
        } else {
            Self::RunEntry
        }
    }
}

/// The launch-at-sign-in entries registered right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoginEntries {
    pub run_entry: bool,
    pub task: bool,
}

impl LoginEntries {
    /// Launch at sign-in is on when either entry exists.
    pub fn enabled(self) -> bool {
        self.run_entry || self.task
    }
}

/// A sign-in task change left for an elevated process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingTask {
    Create,
    Delete,
}

/// The changes that bring the entries in line with what is wanted, applied in field order:
/// a wanted entry is added before the one it replaces is removed, so a failure part-way never
/// leaves launch at sign-in off when it should be on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoginPlan {
    pub enable_run_entry: bool,
    pub create_task: bool,
    pub delete_task: bool,
    pub disable_run_entry: bool,
    pub pending: Option<PendingTask>,
}

impl LoginPlan {
    /// `enabled`: whether the app should start at sign-in. `elevated`: whether this process can
    /// change the sign-in task. Without elevation a wanted task waits while the login entry
    /// keeps launch at sign-in working (it asks for elevation at start), and turning launch at
    /// sign-in off changes nothing while a task still exists, so the switch never shows off
    /// while the app would still start.
    pub fn new(
        current: LoginEntries,
        enabled: bool,
        mechanism: LoginMechanism,
        elevated: bool,
    ) -> Self {
        let mut plan = Self::default();
        let task_wanted = enabled && mechanism == LoginMechanism::ElevatedTask;
        if task_wanted != current.task {
            let change = if task_wanted {
                PendingTask::Create
            } else {
                PendingTask::Delete
            };
            if !elevated {
                plan.pending = Some(change);
                if !enabled {
                    return plan;
                }
            } else if task_wanted {
                plan.create_task = true;
            } else {
                plan.delete_task = true;
            }
        }
        let task_after = (current.task || plan.create_task) && !plan.delete_task;
        let run_entry_wanted =
            enabled && !(mechanism == LoginMechanism::ElevatedTask && task_after);
        plan.enable_run_entry = run_entry_wanted && !current.run_entry;
        plan.disable_run_entry = !run_entry_wanted && current.run_entry;
        plan
    }

    /// Whether nothing changes now.
    pub fn is_noop(&self) -> bool {
        !(self.enable_run_entry || self.create_task || self.delete_task || self.disable_run_entry)
    }

    /// The entries once every change has been applied.
    pub fn outcome(&self, current: LoginEntries) -> LoginEntries {
        LoginEntries {
            run_entry: (current.run_entry || self.enable_run_entry) && !self.disable_run_entry,
            task: (current.task || self.create_task) && !self.delete_task,
        }
    }
}

/// The Task Scheduler task that starts the app elevated when one user signs in. It runs only
/// while that user is signed in (interactive token, so no password is stored) and grants that
/// user read access only, so an unelevated process can see the task but not change or run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInTask {
    user_sid: String,
    exe: PathBuf,
}

impl SignInTask {
    /// Task Scheduler folder holding one task per user; the uninstaller removes it with every
    /// task in it (`packaging/windows/scripts/common.ps1`).
    pub const FOLDER: &'static str = "Arcane Uplink";
    /// Lets the shell create the notification area before the app adds its tray icon.
    const DELAY: &'static str = "PT15S";

    pub fn new(user_sid: impl Into<String>, exe: impl Into<PathBuf>) -> Self {
        Self {
            user_sid: user_sid.into(),
            exe: exe.into(),
        }
    }

    /// Full task path; per user, as task names are machine-wide.
    pub fn name(&self) -> String {
        format!("\\{}\\Start at sign-in {}", Self::FOLDER, self.user_sid)
    }

    /// The executable as the task's command, quoted when it contains spaces. A `%` is refused:
    /// Task Scheduler expands environment variables in the command, which the user can set.
    pub fn command(&self) -> Result<String, AutostartError> {
        let path = self.exe.to_str().ok_or(AutostartError::NotUtf8)?;
        if path.contains('%') {
            return Err(AutostartError::Task(format!(
                "the executable path contains '%': {path}"
            )));
        }
        Ok(Elevation::quote_arg(path))
    }

    /// The task definition in the Task Scheduler schema.
    pub fn definition(&self) -> Result<String, AutostartError> {
        if !is_sid(&self.user_sid) {
            return Err(AutostartError::Task(format!(
                "not a user SID: {}",
                self.user_sid
            )));
        }
        let command = xml_escape(&self.command()?);
        let arguments = xml_escape(AUTOSTART_ARG);
        let sid = &self.user_sid;
        let delay = Self::DELAY;
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>{APP_NAME}</Author>
    <Description>Starts {APP_NAME} as administrator when you sign in. Turn off "Always run as administrator" or "Start Arcane Uplink when I sign in" in Settings to remove it.</Description>
    <SecurityDescriptor>D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FR;;;{sid})</SecurityDescriptor>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{sid}</UserId>
      <Delay>{delay}</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{sid}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>false</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#
        ))
    }

    /// The definition as written for `schtasks /XML`: UTF-16LE with a byte order mark, matching
    /// the declared encoding and what Task Scheduler itself exports.
    pub fn definition_bytes(&self) -> Result<Vec<u8>, AutostartError> {
        let xml = self.definition()?;
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
        Ok(bytes)
    }

    pub fn create_args(&self, definition: &Path) -> Vec<OsString> {
        vec![
            "/Create".into(),
            "/TN".into(),
            self.name().into(),
            "/XML".into(),
            definition.as_os_str().to_owned(),
            "/F".into(),
        ]
    }

    pub fn delete_args(&self) -> Vec<OsString> {
        vec![
            "/Delete".into(),
            "/TN".into(),
            self.name().into(),
            "/F".into(),
        ]
    }

    pub fn query_args(&self) -> Vec<OsString> {
        vec!["/Query".into(), "/TN".into(), self.name().into()]
    }
}

fn is_sid(value: &str) -> bool {
    value.starts_with("S-1-")
        && value.len() > 4
        && value[4..]
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Both launch-at-sign-in entries for the running executable.
pub struct LaunchAtLogin {
    run_entry: Autostart,
    task: Result<SignInTask, String>,
}

impl LaunchAtLogin {
    /// `with_task`: whether the sign-in task is used at all; only a Windows administrator can.
    pub fn new(with_task: bool) -> Result<Self, AutostartError> {
        let run_entry = Autostart::new()?;
        let task = if with_task {
            os::current_user_sid()
                .and_then(|sid| Ok(SignInTask::new(sid, std::env::current_exe()?)))
                .map_err(|e| e.to_string())
        } else {
            Err("starting as administrator at sign-in is not available".into())
        };
        Ok(Self { run_entry, task })
    }

    pub fn entries(&self) -> Result<LoginEntries, AutostartError> {
        let task = match &self.task {
            Ok(task) => os::task_exists(task)?,
            Err(_) => false,
        };
        Ok(LoginEntries {
            run_entry: self.run_entry.is_enabled()?,
            task,
        })
    }

    pub fn set_run_entry(&self, enabled: bool) -> Result<(), AutostartError> {
        self.run_entry.set_enabled(enabled)
    }

    /// Creates or deletes the sign-in task; needs an elevated process.
    pub fn set_task(&self, enabled: bool) -> Result<(), AutostartError> {
        let task = self
            .task
            .as_ref()
            .map_err(|e| AutostartError::Task(e.clone()))?;
        if enabled {
            os::create_task(task)
        } else {
            os::delete_task(task)
        }
    }
}

#[cfg(windows)]
mod os {
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows::core::{w, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::{AutostartError, SignInTask};

    /// Keeps `schtasks.exe` from flashing a console window from this GUI process.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// The SID of the user this process runs as, from its token rather than the environment.
    pub fn current_user_sid() -> Result<String, AutostartError> {
        let failed = |e: windows::core::Error| AutostartError::Task(e.message());
        let mut token = HANDLE::default();
        // SAFETY: `token` is a valid out pointer; the handle is closed below.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(failed)?;
        let mut len = 0u32;
        // SAFETY: a null buffer asks for the required size.
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        }
        let mut buffer = vec![0u8; len as usize];
        // SAFETY: `buffer` holds `len` writable bytes.
        let queried = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                len,
                &mut len,
            )
        };
        // SAFETY: the handle was opened above and is closed once.
        unsafe {
            let _ = CloseHandle(token);
        }
        queried.map_err(failed)?;
        if buffer.len() < std::mem::size_of::<TOKEN_USER>() {
            return Err(AutostartError::Task("the token has no user".into()));
        }
        // SAFETY: the buffer holds a TOKEN_USER whose SID points into the same buffer.
        let sid = unsafe { buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned() }
            .User
            .Sid;
        let mut text = PWSTR::null();
        // SAFETY: `sid` stays valid while `buffer` lives.
        unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(failed)?;
        // SAFETY: on success `text` is a LocalAlloc'd, nul-terminated string.
        let value = unsafe { text.to_string() };
        // SAFETY: `text` was allocated by ConvertSidToStringSidW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        value.map_err(|e| AutostartError::Task(e.to_string()))
    }

    /// The Windows directory from the machine registry, which only administrators can change;
    /// the `SystemRoot` variable can be overridden by the user.
    fn windows_dir() -> Result<PathBuf, AutostartError> {
        let mut buffer = [0u16; 260];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        // SAFETY: `buffer` holds `size` writable bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
                w!("SystemRoot"),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_err() {
            return Err(AutostartError::Task(format!(
                "cannot find the Windows directory ({})",
                status.0
            )));
        }
        let chars = (size as usize / 2).saturating_sub(1);
        Ok(PathBuf::from(String::from_utf16_lossy(&buffer[..chars])))
    }

    fn schtasks(args: &[OsString]) -> Result<std::process::Output, AutostartError> {
        let exe = windows_dir()?.join("System32").join("schtasks.exe");
        Ok(Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output()?)
    }

    fn checked(output: std::process::Output) -> Result<(), AutostartError> {
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.trim().trim_start_matches("ERROR:").trim();
        Err(AutostartError::Task(if reason.is_empty() {
            format!("schtasks exited with {}", output.status)
        } else {
            reason.to_owned()
        }))
    }

    /// A task this user cannot read reports the same as a missing one.
    pub fn task_exists(task: &SignInTask) -> Result<bool, AutostartError> {
        Ok(schtasks(&task.query_args())?.status.success())
    }

    /// The definition goes through a new file in the Windows temp folder: unelevated processes
    /// cannot open files an administrator creates there, unlike the user's own temp folder.
    pub fn create_task(task: &SignInTask) -> Result<(), AutostartError> {
        let bytes = task.definition_bytes()?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = windows_dir()?.join("Temp").join(format!(
            "arcane-uplink-task-{}-{stamp}.xml",
            std::process::id()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = written
            .map_err(AutostartError::from)
            .and_then(|()| schtasks(&task.create_args(&path)))
            .and_then(checked);
        let _ = std::fs::remove_file(&path);
        result
    }

    pub fn delete_task(task: &SignInTask) -> Result<(), AutostartError> {
        checked(schtasks(&task.delete_args())?)
    }
}

#[cfg(not(windows))]
mod os {
    use super::{AutostartError, SignInTask};

    fn unsupported() -> AutostartError {
        AutostartError::Task("only available on Windows".into())
    }

    pub fn current_user_sid() -> Result<String, AutostartError> {
        Err(unsupported())
    }

    pub fn task_exists(_task: &SignInTask) -> Result<bool, AutostartError> {
        Ok(false)
    }

    pub fn create_task(_task: &SignInTask) -> Result<(), AutostartError> {
        Err(unsupported())
    }

    pub fn delete_task(_task: &SignInTask) -> Result<(), AutostartError> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

    fn task(exe: &str) -> SignInTask {
        SignInTask::new(SID, exe)
    }

    fn entries(run_entry: bool, task: bool) -> LoginEntries {
        LoginEntries { run_entry, task }
    }

    #[test]
    fn the_task_command_quotes_a_path_with_spaces() {
        let spaced = task(r"C:\Program Files\Arcane Uplink\uplink-ui.exe");
        assert_eq!(
            spaced.command().unwrap(),
            r#""C:\Program Files\Arcane Uplink\uplink-ui.exe""#
        );
        assert_eq!(
            task(r"C:\Tools\uplink-ui.exe").command().unwrap(),
            r"C:\Tools\uplink-ui.exe"
        );
        let xml = spaced.definition().unwrap();
        assert!(xml.contains(
            "<Command>&quot;C:\\Program Files\\Arcane Uplink\\uplink-ui.exe&quot;</Command>"
        ));
        assert!(xml.contains("<Arguments>--autostart</Arguments>"));
    }

    #[test]
    fn the_task_command_escapes_xml_and_refuses_environment_variables() {
        let xml = task(r"C:\R&D <x>\uplink-ui.exe").definition().unwrap();
        assert!(xml.contains(r"<Command>&quot;C:\R&amp;D &lt;x&gt;\uplink-ui.exe&quot;</Command>"));
        assert!(task(r"C:\%APPDATA%\uplink-ui.exe").command().is_err());
    }

    #[test]
    fn the_task_starts_elevated_at_this_users_sign_in_without_a_password() {
        let xml = task(r"C:\Program Files\Arcane Uplink\uplink-ui.exe")
            .definition()
            .unwrap();
        for expected in [
            format!("<LogonTrigger>\n      <Enabled>true</Enabled>\n      <UserId>{SID}</UserId>"),
            format!("<UserId>{SID}</UserId>\n      <LogonType>InteractiveToken</LogonType>"),
            "<RunLevel>HighestAvailable</RunLevel>".into(),
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>".into(),
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>".into(),
            "<AllowStartOnDemand>false</AllowStartOnDemand>".into(),
            format!("D:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;FR;;;{SID})"),
        ] {
            assert!(xml.contains(&expected), "missing {expected}");
        }
        for forbidden in ["Password", "<LogonType>S4U", "<LogonType>Password"] {
            assert!(!xml.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn the_definition_is_utf16_with_a_byte_order_mark() {
        let task = task(r"C:\Tools\uplink-ui.exe");
        let bytes = task.definition_bytes().unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]);
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&units).unwrap(),
            task.definition().unwrap()
        );
    }

    #[test]
    fn a_malformed_sid_is_refused() {
        for sid in ["", "S-1-", "S-1-5-21-x", "admin", "S-1-5-21-1</UserId>"] {
            assert!(
                SignInTask::new(sid, r"C:\uplink-ui.exe")
                    .definition()
                    .is_err(),
                "{sid}"
            );
        }
    }

    #[test]
    fn schtasks_arguments_name_the_per_user_task_in_the_app_folder() {
        let task = task(r"C:\Program Files\Arcane Uplink\uplink-ui.exe");
        let name = format!("\\Arcane Uplink\\Start at sign-in {SID}");
        assert_eq!(task.name(), name);
        let file = Path::new(r"C:\Windows\Temp\a b.xml");
        assert_eq!(
            task.create_args(file),
            [
                "/Create",
                "/TN",
                &name,
                "/XML",
                r"C:\Windows\Temp\a b.xml",
                "/F"
            ]
            .map(OsString::from)
        );
        assert_eq!(
            task.delete_args(),
            ["/Delete", "/TN", &name, "/F"].map(OsString::from)
        );
        assert_eq!(
            task.query_args(),
            ["/Query", "/TN", &name].map(OsString::from)
        );
    }

    #[test]
    fn the_task_is_used_only_for_an_administrator_with_the_setting_on() {
        use AdminAccess::*;
        for admin in [Unsupported, Standard, Administrator, Elevated] {
            assert_eq!(
                LoginMechanism::for_setting(false, admin),
                LoginMechanism::RunEntry
            );
        }
        for (admin, mechanism) in [
            (Unsupported, LoginMechanism::RunEntry),
            (Standard, LoginMechanism::RunEntry),
            (Administrator, LoginMechanism::ElevatedTask),
            (Elevated, LoginMechanism::ElevatedTask),
        ] {
            assert_eq!(LoginMechanism::for_setting(true, admin), mechanism);
        }
    }

    #[test]
    fn an_elevated_process_swaps_the_login_entry_for_the_task_and_back() {
        use LoginMechanism::*;
        let to_task = LoginPlan::new(entries(true, false), true, ElevatedTask, true);
        assert_eq!(
            to_task,
            LoginPlan {
                create_task: true,
                disable_run_entry: true,
                ..LoginPlan::default()
            }
        );
        assert_eq!(to_task.outcome(entries(true, false)), entries(false, true));

        let back = LoginPlan::new(entries(false, true), true, RunEntry, true);
        assert_eq!(
            back,
            LoginPlan {
                enable_run_entry: true,
                delete_task: true,
                ..LoginPlan::default()
            }
        );
        assert_eq!(back.outcome(entries(false, true)), entries(true, false));

        let off = LoginPlan::new(entries(true, true), false, ElevatedTask, true);
        assert_eq!(off.outcome(entries(true, true)), entries(false, false));
        assert_eq!(off.pending, None);

        let on = LoginPlan::new(entries(false, false), true, ElevatedTask, true);
        assert_eq!(on.outcome(entries(false, false)), entries(false, true));
    }

    #[test]
    fn without_elevation_task_changes_wait_and_the_login_entry_keeps_sign_in_working() {
        use LoginMechanism::*;
        let on = LoginPlan::new(entries(false, false), true, ElevatedTask, false);
        assert_eq!(on.pending, Some(PendingTask::Create));
        assert_eq!(on.outcome(entries(false, false)), entries(true, false));

        let waiting = LoginPlan::new(entries(true, false), true, ElevatedTask, false);
        assert!(waiting.is_noop());
        assert_eq!(waiting.pending, Some(PendingTask::Create));

        let setting_off = LoginPlan::new(entries(false, true), true, RunEntry, false);
        assert_eq!(setting_off.pending, Some(PendingTask::Delete));
        assert_eq!(
            setting_off.outcome(entries(false, true)),
            entries(true, true)
        );

        let task_there = LoginPlan::new(entries(true, true), true, ElevatedTask, false);
        assert_eq!(task_there.pending, None);
        assert_eq!(
            task_there.outcome(entries(true, true)),
            entries(false, true)
        );
    }

    #[test]
    fn turning_off_without_elevation_changes_nothing_while_the_task_exists() {
        let plan = LoginPlan::new(
            entries(true, true),
            false,
            LoginMechanism::ElevatedTask,
            false,
        );
        assert!(plan.is_noop());
        assert_eq!(plan.pending, Some(PendingTask::Delete));

        let entry_only =
            LoginPlan::new(entries(true, false), false, LoginMechanism::RunEntry, false);
        assert_eq!(
            entry_only.outcome(entries(true, false)),
            entries(false, false)
        );
        assert_eq!(entry_only.pending, None);
    }

    #[test]
    fn nothing_changes_when_the_entries_already_match() {
        use LoginMechanism::*;
        for (current, enabled, mechanism) in [
            (entries(false, false), false, RunEntry),
            (entries(false, false), false, ElevatedTask),
            (entries(true, false), true, RunEntry),
            (entries(false, true), true, ElevatedTask),
        ] {
            for elevated in [false, true] {
                let plan = LoginPlan::new(current, enabled, mechanism, elevated);
                assert_eq!(plan, LoginPlan::default(), "{current:?} {mechanism:?}");
            }
        }
    }

    #[test]
    fn the_uninstaller_removes_the_task_folder() {
        let common = include_str!("../../../../packaging/windows/scripts/common.ps1");
        let preuninstall = include_str!("../../../../packaging/windows/scripts/preuninstall.ps1");
        let installer = include_str!("../../../../packaging/windows/installer.nsi");
        assert!(common.contains(&format!(
            "$script:SignInTaskFolder = '\\{}'",
            SignInTask::FOLDER
        )));
        assert!(common.contains("function Remove-UplinkSignInTask"));
        assert!(preuninstall.contains("Remove-UplinkSignInTask"));
        let uninstall = installer
            .split("Section Uninstall")
            .nth(1)
            .and_then(|section| section.split("SectionEnd").next())
            .expect("uninstall section");
        assert!(uninstall.contains("!insertmacro UPLINK_HOOK_PREUNINSTALL"));
        let hook = installer
            .split("!macro UPLINK_HOOK_PREUNINSTALL")
            .nth(1)
            .and_then(|m| m.split("!macroend").next())
            .expect("preuninstall hook");
        assert!(hook.contains(r"resources\scripts\preuninstall.ps1"));
    }
}
