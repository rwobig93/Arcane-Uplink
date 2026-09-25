//! The guard behind `console --privileged` (item 18-1).
//!
//! `PrivilegeMode` used to be a hardcoded literal per CLI entry point -
//! `console` always passed `Degraded`, the service hosts always passed
//! `Privileged` - so it was never actually derived from the process token
//! anywhere. This module is that derivation, plus the refusal path that
//! fires when a caller asks for `Privileged` without a process that is
//! genuinely elevated.
//!
//! [`require_privileged_elevation`] takes the OS probe as a parameter rather
//! than calling [`is_process_elevated`] itself, so the refusal path is
//! unit-testable without the test process being elevated - a guard that can
//! only be tested by being an administrator is a guard that will not be
//! tested.

use anyhow::bail;

/// Whether the current process token is genuinely elevated: Administrator
/// (with the Administrators group actually enabled, not merely available
/// behind a UAC-filtered token) on Windows, `euid 0` on Linux. Platforms
/// where the agent has no privileged path report `false` rather than
/// erroring, matching `authz::platform_authorizer`'s deny-by-default
/// fallback for unsupported platforms.
#[cfg(windows)]
pub fn is_process_elevated() -> anyhow::Result<bool> {
    crate::service_windows::is_elevated()
}

/// See [`is_process_elevated`] above.
#[cfg(target_os = "linux")]
pub fn is_process_elevated() -> anyhow::Result<bool> {
    Ok(nix::unistd::geteuid().is_root())
}

/// See [`is_process_elevated`] above.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn is_process_elevated() -> anyhow::Result<bool> {
    Ok(false)
}

/// Refuses `--privileged` unless `is_elevated` reports a genuinely elevated
/// process. Never falls back to `Degraded` - a silent fallback would
/// recreate exactly the false confidence this guard exists to remove (the
/// project's own docs already claim elevation works when today it does
/// nothing, since `Degraded` never attempts ETW/raw-socket/SMART).
///
/// `is_elevated` is injected rather than hardcoded to
/// [`is_process_elevated`] so tests can exercise both outcomes without the
/// test process itself needing to be an administrator or root.
pub fn require_privileged_elevation(
    is_elevated: impl FnOnce() -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    if !is_elevated()? {
        bail!(
            "--privileged requires a genuinely elevated process (Administrator on Windows, \
             root on Linux); re-run from an elevated shell, or drop --privileged to run \
             degraded"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_when_not_elevated() {
        let err = require_privileged_elevation(|| Ok(false)).unwrap_err();
        assert!(err.to_string().contains("--privileged"));
    }

    #[test]
    fn accepts_when_elevated() {
        require_privileged_elevation(|| Ok(true)).unwrap();
    }

    #[test]
    fn propagates_a_failed_probe_rather_than_treating_it_as_unelevated() {
        // A probe error (e.g. the Windows API call itself failing) must not
        // be swallowed into "not elevated" - that would also be a silent
        // path to running degraded when the caller asked for privileged.
        let err = require_privileged_elevation(|| anyhow::bail!("token query failed")).unwrap_err();
        assert!(err.to_string().contains("token query failed"));
    }
}
