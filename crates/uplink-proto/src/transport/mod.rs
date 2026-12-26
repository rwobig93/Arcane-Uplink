//! Transport abstraction and the two OS backends.
//!
//! Location choice: the transport (including the named pipe DACL, peer
//! credential capture and the client-side anti-squatting check) lives here in
//! `uplink-proto` rather than in `uplink-agent`, because both ends need it:
//! the agent binds/accepts and the `uplink-ui` app connects. *Authorisation
//! decisions* (mapping a peer to a permission tier, polkit) live in
//! `uplink-agent::authz`, which only consumes the [`PeerCredentials`]
//! captured here.
//!
//! Windows backend: tokio's built-in named pipe support
//! (`tokio::net::windows::named_pipe`) rather than the `interprocess` crate.
//! tokio already exposes everything the security design needs
//! (`create_with_security_attributes_raw`, `reject_remote_clients`,
//! `first_pipe_instance`, raw handles for `ImpersonateNamedPipeClient` /
//! `GetNamedPipeClientProcessId`), integrates with the runtime both processes
//! already use, and avoids a second async I/O abstraction layer.

pub mod policy;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

/// Default Windows endpoint.
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\arcane-uplink";
/// Default Unix endpoint. `/run/arcane-uplink/` must be created by the
/// service manager (systemd `RuntimeDirectory=arcane-uplink`), not the agent.
pub const DEFAULT_SOCKET_PATH: &str = "/run/arcane-uplink/agent.sock";

/// Address of the agent: a named pipe path on Windows, a socket path on Unix.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Endpoint(OsString);

impl Endpoint {
    pub fn new(path: impl Into<OsString>) -> Self {
        Self(path.into())
    }

    /// The production endpoint for the current OS.
    pub fn platform_default() -> Self {
        if cfg!(windows) {
            Self::new(DEFAULT_PIPE_NAME)
        } else {
            Self::new(DEFAULT_SOCKET_PATH)
        }
    }

    /// A process-unique endpoint for tests and side-by-side dev agents
    /// (`\\.\pipe\arcane-uplink-<tag>-<pid>-<n>` or a socket in the temp dir).
    pub fn unique(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("arcane-uplink-{tag}-{}-{n}", std::process::id());
        if cfg!(windows) {
            Self::new(format!(r"\\.\pipe\{name}"))
        } else {
            Self::new(std::env::temp_dir().join(format!("{name}.sock")))
        }
    }

    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.to_string_lossy())
    }
}

/// Which server identities a client accepts at the other end of the endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ServerTrust {
    /// Production: the server must run as SYSTEM/Administrators (Windows,
    /// judged by pipe owner) or root/the `arcane-uplink` service account
    /// (Unix, judged by `SO_PEERCRED`).
    #[default]
    Privileged,
    /// Development: additionally accept a server running as the client's own
    /// user (agent started in console mode). Never use in release builds.
    PrivilegedOrCurrentUser,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransportOptions {
    pub server_trust: ServerTrust,
    /// Unix only: group given ownership of the socket (mode `0660`). `None`
    /// leaves the agent's primary group. Ignored on Windows.
    pub unix_socket_group: Option<String>,
}

/// OS identity of a connected client, captured by the transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCredentials {
    Windows(WindowsPeer),
    Unix(UnixPeer),
}

impl PeerCredentials {
    pub fn pid(&self) -> Option<u32> {
        match self {
            PeerCredentials::Windows(peer) => Some(peer.pid),
            PeerCredentials::Unix(peer) => peer.pid,
        }
    }
}

impl fmt::Display for PeerCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PeerCredentials::Windows(p) => write!(
                f,
                "pid={} sid={} system={} elevated_admin={} interactive={}",
                p.pid, p.user_sid, p.is_local_system, p.is_elevated_admin, p.is_interactive
            ),
            PeerCredentials::Unix(p) => write!(
                f,
                "pid={:?} uid={} gid={} start_time={:?}",
                p.pid, p.uid, p.gid, p.process_start_time
            ),
        }
    }
}

/// Captured from the client's impersonation token
/// (`ImpersonateNamedPipeClient` + `CheckTokenMembership`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPeer {
    /// From `GetNamedPipeClientProcessId`.
    pub pid: u32,
    pub user_sid: String,
    pub is_local_system: bool,
    /// Administrators SID *enabled* in the token (i.e. elevated; UAC filtered
    /// tokens only carry it as deny-only and report `false`).
    pub is_elevated_admin: bool,
    pub is_interactive: bool,
}

/// Captured via `SO_PEERCRED` at accept time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixPeer {
    pub pid: Option<u32>,
    pub uid: u32,
    pub gid: u32,
    /// `/proc/<pid>/stat` start time, read at accept so polkit checks cannot
    /// be redirected to a different process that re-used the PID.
    pub process_start_time: Option<u64>,
}

/// A server-side connection that can report its peer's OS identity.
pub trait ServerConnection: AsyncRead + AsyncWrite + Send + Unpin + 'static {
    /// Resolves the peer's identity. Must be called only after at least one
    /// frame has been read (Windows impersonates the context of the last
    /// message read). Any error must be treated as "unauthorised".
    fn peer_credentials(&self) -> io::Result<PeerCredentials>;
}

#[async_trait]
pub trait Listener: Send + 'static {
    type Connection: ServerConnection;

    async fn accept(&mut self) -> io::Result<Self::Connection>;
}

/// Binds agent endpoints and connects client endpoints for one OS backend.
#[async_trait]
pub trait Transport: Clone + Send + Sync + 'static {
    type Listener: Listener;
    type ClientStream: AsyncRead + AsyncWrite + Send + Unpin + 'static;

    /// Creates the endpoint with its OS access controls applied. Must be
    /// called inside a tokio runtime.
    fn bind(&self, endpoint: &Endpoint) -> io::Result<Self::Listener>;

    /// Whether [`Self::bind`] failed because another process holds the
    /// endpoint name, so that a later attempt can succeed.
    fn name_taken(&self, _error: &io::Error) -> bool {
        false
    }

    /// Connects to the endpoint and verifies the server's identity against
    /// [`TransportOptions::server_trust`] before returning.
    async fn connect(&self, endpoint: &Endpoint) -> io::Result<Self::ClientStream>;
}

#[cfg(windows)]
pub type PlatformTransport = windows::NamedPipeTransport;
#[cfg(unix)]
pub type PlatformTransport = unix::UnixSocketTransport;
