//! The guard behind `console --privileged`.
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

use anyhow::{bail, Context};
use uplink_core::build_identity::BuildIdentity;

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

/// Refuses a privileged development console on the machine-wide data root while
/// an installed service is serving. The two builds have different endpoints, so
/// the bind that stops a second agent of the same build does not stop this one,
/// and both would write to one database. A `--data-dir` of its own is fine.
///
/// `installed_is_serving` is injected so tests need no installed service.
pub fn require_unused_data_root(
    identity: &BuildIdentity,
    has_own_data_dir: bool,
    installed_is_serving: impl FnOnce() -> std::io::Result<bool>,
) -> anyhow::Result<()> {
    if !identity.is_dev() || has_own_data_dir {
        return Ok(());
    }
    if installed_is_serving().context("looking for a running Arcane Uplink service")? {
        bail!(
            "the installed Arcane Uplink service is running and uses the default data directory; \
             stop it, or on Windows pass --data-dir <DIR> to run beside it"
        );
    }
    Ok(())
}

/// Whether an agent serves the installed endpoint. Lists the pipe names instead
/// of opening the pipe, which would take one of the service's connections.
#[cfg(windows)]
pub fn installed_agent_is_serving() -> std::io::Result<bool> {
    is_serving(BuildIdentity::INSTALLED.endpoint())
}

/// See [`installed_agent_is_serving`] above; a stale socket file refuses the
/// connection.
#[cfg(unix)]
pub fn installed_agent_is_serving() -> std::io::Result<bool> {
    Ok(std::os::unix::net::UnixStream::connect(BuildIdentity::INSTALLED.endpoint()).is_ok())
}

#[cfg(windows)]
fn is_serving(pipe: &str) -> std::io::Result<bool> {
    const PIPES: &str = r"\\.\pipe\";
    let wanted = pipe.strip_prefix(PIPES).unwrap_or(pipe);
    for entry in std::fs::read_dir(PIPES)? {
        if entry?.file_name().eq_ignore_ascii_case(wanted) {
            return Ok(true);
        }
    }
    Ok(false)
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

    #[test]
    fn a_dev_console_is_refused_on_the_data_of_a_running_installed_service() {
        let dev = BuildIdentity::current();
        if !dev.is_dev() {
            return;
        }
        let err = require_unused_data_root(dev, false, || Ok(true)).unwrap_err();
        assert!(err.to_string().contains("--data-dir"));
        require_unused_data_root(dev, false, || Ok(false)).unwrap();
        require_unused_data_root(dev, false, || Err(std::io::ErrorKind::Other.into()))
            .expect_err("a failed look is not 'no service'");
        require_unused_data_root(dev, true, || panic!("its own data needs no look")).unwrap();
    }

    #[test]
    fn an_installed_build_keeps_relying_on_the_endpoint_bind() {
        require_unused_data_root(&BuildIdentity::INSTALLED, false, || panic!("looked")).unwrap();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_served_pipe_is_found_without_connecting_to_it() {
        use uplink_proto::transport::{Endpoint, PlatformTransport, Transport};

        let endpoint = Endpoint::unique("elevation-serving");
        let pipe = endpoint.to_string();
        assert!(!is_serving(&pipe).unwrap());
        let listener = PlatformTransport::default().bind(&endpoint).unwrap();
        assert!(is_serving(&pipe).unwrap());
        drop(listener);
        assert!(!is_serving(&pipe).unwrap());
    }
}
