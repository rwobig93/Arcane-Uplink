//! `uplink-agent act-helper`: the Linux root action helper.
//!
//! systemd starts one instance per connection of `arcane-uplink-act.socket`
//! (`Accept=yes`), with the accepted socket as stdin and stdout. The socket
//! is `0600` and owned by the agent's service account, and the helper trusts
//! nothing the agent says on top of that:
//!
//! - [`auth::PeerGate`]: `SO_PEERCRED` must be the agent account, checked
//!   before a byte is read;
//! - [`protocol`]: one bounded request line, strict shape, version 1;
//! - the entity safety policy on the request, and again by the operations on
//!   every resolved target;
//! - [`auth::SubjectAuthority`]: the app process the agent acts for must
//!   still exist with the start time and uid the agent saw, and polkit must
//!   authorise it for the action's class (`dev.arcaneuplink.act` or
//!   `dev.arcaneuplink.inspect`), so a compromised agent account cannot act
//!   without a human authenticating;
//! - [`ops`]: the operations themselves.
//!
//! Every request ends in one journal line (job, caller uid, kind, outcome).

pub mod auth;
pub mod ops;
pub mod protocol;
pub mod session;
#[cfg(test)]
pub(crate) mod shipped;
#[cfg(test)]
mod tests;

/// Exit status when the helper refused the connection or could not start.
pub const EXIT_REFUSED: u8 = 1;

/// Runs one helper instance; returns the process exit status.
#[cfg(target_os = "linux")]
pub fn run_main() -> u8 {
    init_logging();
    match linux::serve_stdin() {
        Ok(session::SessionEnd::Answered { .. }) => 0,
        Ok(end) => {
            tracing::warn!(?end, "action helper ended without answering");
            EXIT_REFUSED
        }
        Err(err) => {
            tracing::error!(err = %format!("{err:#}"), "action helper could not start");
            EXIT_REFUSED
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn run_main() -> u8 {
    eprintln!("uplink-agent: act-helper is only available on Linux");
    EXIT_REFUSED
}

/// stdout is the socket, so logs go to stderr, which the unit sends to the
/// journal (which adds its own timestamps).
#[cfg(target_os = "linux")]
pub(crate) fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::INFO)
        .try_init();
}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    use std::future::Future;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::fs::FileTypeExt;
    use std::sync::Arc;

    use anyhow::{bail, Context};
    use nix::unistd::{geteuid, User};
    use uplink_core::entity_policy::OsFlavor;
    use uplink_proto::transport::policy::AGENT_SERVICE_ACCOUNT;

    use super::auth::{PeerCred, PeerGate, ProcSubjectProbe, SubjectAuthority};
    use super::ops::{LinuxOperations, OpsContext};
    use super::session::{HelperSession, SessionEnd};
    use crate::actions::ActionPolicy;
    use crate::polkit::ZbusPolkitAuthority;

    pub fn serve_stdin() -> anyhow::Result<SessionEnd> {
        with_connection("act", |gate, peer, socket| async move {
            let operations = LinuxOperations::system(OpsContext {
                agent_pid: peer.pid,
                helper_pid: std::process::id(),
            });
            let session = HelperSession::new(
                gate,
                ActionPolicy::new(uplink_osops::env::HostPathEnv::system(), OsFlavor::Linux),
                SubjectAuthority::new(
                    Arc::new(ZbusPolkitAuthority::default()),
                    Arc::new(ProcSubjectProbe),
                ),
                Arc::new(operations),
            );
            let (reader, writer) = socket.into_split();
            session.serve(peer, reader, writer).await
        })
    }

    /// Runs `serve` as root on the connection systemd passed on stdin.
    /// `serve` has to ask the gate about the peer before it does anything.
    pub(crate) fn with_connection<T, F: Future<Output = T>>(
        helper: &str,
        serve: impl FnOnce(PeerGate, PeerCred, tokio::net::UnixStream) -> F,
    ) -> anyhow::Result<T> {
        if !geteuid().is_root() {
            bail!("{helper}-helper must run as root (arcane-uplink-{helper}@.service)");
        }
        // SAFETY: fd 0 is the accepted connection systemd passed in
        // (StandardInput=socket); nothing else in this process owns it.
        let stdin = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(0) });
        if !stdin
            .metadata()
            .context("inspecting stdin")?
            .file_type()
            .is_socket()
        {
            bail!(
                "stdin is not a socket; {helper}-helper runs only from arcane-uplink-{helper}.socket"
            );
        }
        let agent_uid = User::from_name(AGENT_SERVICE_ACCOUNT)
            .ok()
            .flatten()
            .map(|user| user.uid.as_raw())
            .with_context(|| format!("the {AGENT_SERVICE_ACCOUNT} account does not exist"))?;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting the runtime")?;
        runtime.block_on(async move {
            let socket = std::os::unix::net::UnixStream::from(OwnedFd::from(stdin));
            socket
                .set_nonblocking(true)
                .context("configuring the socket")?;
            let socket = tokio::net::UnixStream::from_std(socket).context("adopting the socket")?;
            let cred = socket.peer_cred().context("reading the peer credentials")?;
            let peer = PeerCred {
                uid: cred.uid(),
                pid: cred.pid().and_then(|pid| u32::try_from(pid).ok()),
            };
            Ok(serve(PeerGate::new(agent_uid), peer, socket).await)
        })
    }
}
