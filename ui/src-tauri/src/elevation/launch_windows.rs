//! Launching the elevated consent helper, Windows only.
//!
//! `ShellExecuteExW` with the `runas` verb is the documented way for an
//! unelevated process to ask Windows for elevation: the request goes to the
//! AppInfo service, which shows the consent UI and - only if the user
//! approves - creates the process with an elevated token. The app is not in
//! that path and cannot influence it.
//!
//! Deliberately **not** `Start-Process -Verb RunAs` through PowerShell. Item
//! 18-2 uses that in `xtask`, but that is developer tooling: shipping it here
//! would mean spawning a scripting host, building a command line that a
//! script must re-parse (a quoting surface that does not exist when the
//! arguments are passed straight to `ShellExecuteExW`), and depending on
//! PowerShell being present and unrestricted on the user's machine. This is
//! the same API `Start-Process -Verb RunAs` itself ends up calling.
//!
//! What the user sees is Windows' own consent dialog for
//! `uplink-agent.exe` - see `docs/security/privilege-boundary-review.md`,
//! "In-the-moment elevation consent", for the exact text and what controls
//! it. The app supplies no text: there is no API to add a reason to the
//! dialog, which is why the app explains the action in its own UI first.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// One elevated launch of the consent helper.
pub struct ElevatedLaunch<'a> {
    /// Absolute path to `uplink-agent.exe`, resolved next to this
    /// executable by the caller - never supplied by the frontend.
    pub program: &'a Path,
    /// The single-use request file.
    pub request: &'a Path,
    /// sha256 of the request file's exact bytes. Fixed here, on the command
    /// line the AppInfo service hands to the new process, which is what makes
    /// the request untamperable after approval.
    pub digest: &'a str,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchResult {
    /// The helper ran to completion with this exit code.
    Exited(u32),
    /// The UAC prompt was dismissed or denied - `ERROR_CANCELLED`. The
    /// process was never created.
    Cancelled,
    TimedOut,
    Failed(String),
}

impl ElevatedLaunch<'_> {
    pub fn run(&self) -> LaunchResult {
        let parameters = match arguments(self.request, self.digest) {
            Ok(parameters) => parameters,
            Err(reason) => return LaunchResult::Failed(reason),
        };
        let program = wide(self.program.as_os_str());
        let parameters = wide(OsStr::new(&parameters));
        let verb = wide(OsStr::new("runas"));

        // SAFETY: `ShellExecuteExW` needs COM on this thread (we are on a
        // blocking pool thread, not Tauri's main thread). Paired with
        // `CoUninitialize` below on every path. `COINIT_DISABLE_OLE1DDE` is
        // the recommended setting for shell execution.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let com_initialised = com.is_ok();

        let mut info = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(std::mem::size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
            // NOCLOSEPROCESS: keep the process handle so the exit code can be
            // read. NOASYNC: do not return before the launch has been fully
            // handed off. FLAG_NO_UI: no extra shell error dialogs - the app
            // reports failures itself. The UAC prompt is unaffected; it is
            // the AppInfo service's, not the shell's.
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(program.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            // Console subsystem binary: start it hidden so an approved action
            // does not flash a console window.
            nShow: SW_HIDE.0,
            ..Default::default()
        };

        // SAFETY: `info` is fully initialised above and outlives the call;
        // every `PCWSTR` points at a NUL-terminated buffer owned by this
        // frame.
        let launched = unsafe { ShellExecuteExW(&mut info) };
        let result = match launched {
            Ok(()) => self.wait_for(info.hProcess),
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => LaunchResult::Cancelled,
            Err(error) => LaunchResult::Failed(format!("Windows refused the launch: {error}")),
        };

        if com_initialised {
            // SAFETY: balances the successful `CoInitializeEx` above.
            unsafe { CoUninitialize() };
        }
        result
    }

    fn wait_for(&self, process: HANDLE) -> LaunchResult {
        if process.is_invalid() {
            return LaunchResult::Failed(
                "Windows reported a successful launch with no process handle".to_string(),
            );
        }
        let timeout = u32::try_from(self.timeout.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: `process` is the handle `SEE_MASK_NOCLOSEPROCESS` gave us;
        // it is closed exactly once below.
        let waited = unsafe { WaitForSingleObject(process, timeout) };
        let result = if waited == WAIT_OBJECT_0 {
            let mut code = 0u32;
            // SAFETY: as above; `code` is a valid out-parameter.
            match unsafe { GetExitCodeProcess(process, &mut code) } {
                Ok(()) => LaunchResult::Exited(code),
                Err(error) => {
                    LaunchResult::Failed(format!("could not read the helper's exit code: {error}"))
                }
            }
        } else {
            LaunchResult::TimedOut
        };
        // SAFETY: the handle is owned by this function and not used again.
        let _ = unsafe { CloseHandle(process) };
        result
    }
}

/// The helper's command line, minus the program name.
///
/// Refuses a quote in either value rather than escaping it. A Windows path
/// cannot contain `"`, and the digest is checked to be hex, so this can only
/// fire if something upstream changed - in which case refusing beats emitting
/// a command line that `CommandLineToArgvW` would split differently from what
/// was intended.
fn arguments(request: &Path, digest: &str) -> Result<String, String> {
    let request = request
        .to_str()
        .ok_or_else(|| "the request path is not valid UTF-16-safe text".to_string())?;
    if request.contains('"') {
        return Err("the request path contains a quote".to_string());
    }
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the request digest is not 64 hexadecimal characters".to_string());
    }
    Ok(format!(
        "elevated-consent --request \"{request}\" --digest {digest}"
    ))
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn builds_the_subcommand_with_a_quoted_path() {
        let line = arguments(
            Path::new(r"C:\Users\First Last\AppData\Local\Temp\c\abc.json"),
            DIGEST,
        )
        .expect("builds");
        assert_eq!(
            line,
            format!(
                r#"elevated-consent --request "C:\Users\First Last\AppData\Local\Temp\c\abc.json" --digest {DIGEST}"#
            )
        );
    }

    /// The digest is the whole anti-substitution mechanism, so a value that
    /// is not a sha256 must never reach the command line - the helper would
    /// refuse it anyway, but not before a UAC prompt had been raised.
    #[test]
    fn refuses_anything_that_is_not_a_sha256_digest() {
        for bad in [
            "",
            "abc",
            &DIGEST[..63],
            &format!("{DIGEST}0"),
            &"z".repeat(64),
        ] {
            assert!(
                arguments(Path::new(r"C:\temp\a.json"), bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn refuses_a_quoted_request_path() {
        assert!(arguments(Path::new(r#"C:\temp\a"b.json"#), DIGEST).is_err());
    }

    #[test]
    fn the_helper_is_always_started_hidden_and_never_through_a_shell() {
        // Guards the two decisions most likely to be "simplified" later: a
        // console subsystem helper launched visible flashes a window on every
        // approved action, and routing through PowerShell would add a
        // re-parsed command line plus a dependency on the scripting host.
        // Only the production half: this test module names the very things
        // it forbids.
        let source = include_str!("launch_windows.rs");
        let production: String = source
            .split("#[cfg(test)]")
            .next()
            .expect("the file has a production half")
            .lines()
            // Comments explain what is deliberately *not* done here.
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(production.contains("nShow: SW_HIDE.0"));
        for forbidden in ["powershell", "Start-Process", "std::process::Command"] {
            assert!(
                !production
                    .to_lowercase()
                    .contains(&forbidden.to_lowercase()),
                "the shipped launch path must not use {forbidden}"
            );
        }
    }
}
