//! Unix domain socket backend.
//!
//! Packaging requirements (not performed by this crate at runtime):
//! - `/run/arcane-uplink/` is created by systemd via
//!   `RuntimeDirectory=arcane-uplink` + `RuntimeDirectoryMode=0750` in the
//!   agent unit (see `crates/uplink-agent/dist/linux/`). The directory mode
//!   also closes the window between `bind()` and `chmod()` below.
//! - The `arcane-uplink` system user/group is created by the install script;
//!   desktop users who may use the UI are added to the group.
//!
//! The socket is created with mode `0660` and group
//! [`TransportOptions::unix_socket_group`].

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{UnixListener, UnixStream};
use uplink_core::flatpak::Flatpak;

use super::policy::{self, EndpointProblem, FlatpakEndpoint, RunFolder, AGENT_SERVICE_ACCOUNT};
use super::{
    Endpoint, Listener, PeerCredentials, ServerConnection, Transport, TransportOptions, UnixPeer,
};

/// Socket file mode: owner and group read/write, nothing for others.
pub const SOCKET_MODE: u32 = 0o660;

/// Removes a stale socket left by a crashed agent. Refuses to touch anything
/// that is not a socket, and refuses to steal a socket another agent is still
/// serving.
fn prepare_socket_path(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
        Ok(meta) if meta.file_type().is_socket() => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("{} is served by another running agent", path.display()),
                ));
            }
            std::fs::remove_file(path)
        }
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} exists and is not a socket; refusing to replace it",
                path.display()
            ),
        )),
    }
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 2 (comm) may contain spaces/parens; fields after the last ')'
    // start at field 3, so field 22 (starttime) is index 19.
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start_time(_pid: u32) -> Option<u64> {
    None
}

fn lookup_uid(user: &str) -> Option<u32> {
    nix::unistd::User::from_name(user)
        .ok()
        .flatten()
        .map(|u| u.uid.as_raw())
}

fn lookup_gid(group: &str) -> Option<u32> {
    nix::unistd::Group::from_name(group)
        .ok()
        .flatten()
        .map(|g| g.gid.as_raw())
}

/// What this process sees of the folder `socket` lies in. A link in its place
/// is no folder: root makes the real one.
fn run_folder(socket: &Path) -> Option<RunFolder> {
    std::fs::symlink_metadata(socket.parent()?)
        .ok()
        .filter(std::fs::Metadata::is_dir)
        .map(|meta| RunFolder {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode(),
            links: meta.nlink(),
        })
}

fn overflow_id(name: &str) -> Option<u32> {
    std::fs::read_to_string(Path::new("/proc/sys/kernel").join(name))
        .ok()
        .and_then(|text| policy::parse_overflow_id(&text))
}

/// The facts for the Flatpak rule, `None` when it does not cover `endpoint`.
fn flatpak_endpoint(endpoint: &Endpoint) -> Option<FlatpakEndpoint> {
    let socket = endpoint.as_os_str();
    FlatpakEndpoint::for_client(Flatpak::is_active(), socket, || FlatpakEndpoint {
        overflow_uid: overflow_id("overflowuid"),
        overflow_gid: overflow_id("overflowgid"),
        agent_gid: lookup_gid(AGENT_SERVICE_ACCOUNT),
        folder: run_folder(Path::new(socket)),
    })
}

/// Names the cause when the sandbox itself is why there is no socket.
fn connect_error(err: io::Error, flatpak: Option<FlatpakEndpoint>) -> io::Error {
    if err.kind() == io::ErrorKind::NotFound && flatpak.is_some_and(|seen| seen.folder_missing()) {
        return EndpointProblem::FlatpakFolderMissing.into_error(err);
    }
    err
}

pub struct UnixSocketListener {
    listener: UnixListener,
    path: PathBuf,
}

impl UnixSocketListener {
    pub fn bind(path: &Path, socket_group: Option<&str>) -> io::Result<Self> {
        prepare_socket_path(path)?;
        let listener = UnixListener::bind(path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "failed to bind {} (the parent directory must be created by the service manager, e.g. systemd RuntimeDirectory=): {err}",
                    path.display()
                ),
            )
        })?;
        let listener = Self {
            listener,
            path: path.to_path_buf(),
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(SOCKET_MODE))?;
        if let Some(group) = socket_group {
            match nix::unistd::Group::from_name(group) {
                Ok(Some(group)) => std::os::unix::fs::chown(path, None, Some(group.gid.as_raw()))?,
                Ok(None) => tracing::warn!(
                    group,
                    "socket group does not exist; only root and the agent's own user can connect"
                ),
                Err(err) => tracing::warn!(group, %err, "failed to resolve socket group"),
            }
        }
        Ok(listener)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UnixSocketListener {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.file_type().is_socket()) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[async_trait]
impl Listener for UnixSocketListener {
    type Connection = UnixServerConnection;

    async fn accept(&mut self) -> io::Result<Self::Connection> {
        let (stream, _) = self.listener.accept().await?;
        // Capture credentials immediately, while the peer process is known to
        // be alive, so the PID/start-time pair identifies that process.
        let peer = stream
            .peer_cred()
            .map(|cred| {
                let pid = policy::visible_pid(cred.pid());
                UnixPeer {
                    pid,
                    uid: cred.uid(),
                    gid: cred.gid(),
                    process_start_time: pid.and_then(process_start_time),
                }
            })
            .map_err(|err| err.to_string());
        Ok(UnixServerConnection { stream, peer })
    }
}

pub struct UnixServerConnection {
    stream: UnixStream,
    peer: Result<UnixPeer, String>,
}

impl ServerConnection for UnixServerConnection {
    fn peer_credentials(&self) -> io::Result<PeerCredentials> {
        self.peer
            .clone()
            .map(PeerCredentials::Unix)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))
    }
}

impl AsyncRead for UnixServerConnection {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for UnixServerConnection {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

#[derive(Debug, Clone, Default)]
pub struct UnixSocketTransport {
    options: TransportOptions,
}

impl UnixSocketTransport {
    pub fn new(options: TransportOptions) -> Self {
        Self { options }
    }
}

#[async_trait]
impl Transport for UnixSocketTransport {
    type Listener = UnixSocketListener;
    type ClientStream = UnixStream;

    fn bind(&self, endpoint: &Endpoint) -> io::Result<Self::Listener> {
        UnixSocketListener::bind(
            Path::new(endpoint.as_os_str()),
            self.options.unix_socket_group.as_deref(),
        )
    }

    async fn connect(&self, endpoint: &Endpoint) -> io::Result<Self::ClientStream> {
        let stream = UnixStream::connect(Path::new(endpoint.as_os_str()))
            .await
            .map_err(|err| connect_error(err, flatpak_endpoint(endpoint)))?;
        let server = stream.peer_cred()?;
        policy::check_unix_server(
            server.uid(),
            server.gid(),
            lookup_uid(AGENT_SERVICE_ACCOUNT),
            nix::unistd::geteuid().as_raw(),
            self.options.server_trust,
            flatpak_endpoint(endpoint),
        )
        .map_err(|problem| {
            // The pid is for the log only: it is hidden inside a Flatpak.
            problem.into_error(format_args!(
                "refusing agent socket served by uid {} (pid {:?}) under {:?}",
                server.uid(),
                policy::visible_pid(server.pid()),
                self.options.server_trust
            ))
        })?;
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::ServerTrust;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn dev_transport() -> UnixSocketTransport {
        UnixSocketTransport::new(TransportOptions {
            server_trust: ServerTrust::PrivilegedOrCurrentUser,
            unix_socket_group: None,
        })
    }

    #[tokio::test]
    async fn socket_is_created_0660_and_reports_peer_credentials() {
        let endpoint = Endpoint::unique("unix-peer");
        let transport = dev_transport();
        let mut listener = transport.bind(&endpoint).unwrap();
        let mode = std::fs::metadata(listener.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, SOCKET_MODE);

        let server = tokio::spawn(async move {
            let mut conn = listener.accept().await.unwrap();
            let mut buf = [0u8; 4];
            conn.read_exact(&mut buf).await.unwrap();
            conn.write_all(b"pong").await.unwrap();
            conn.peer_credentials().unwrap()
        });
        let mut client = transport.connect(&endpoint).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");

        match server.await.unwrap() {
            PeerCredentials::Unix(peer) => {
                assert_eq!(peer.uid, nix::unistd::geteuid().as_raw());
                assert_eq!(peer.pid, Some(std::process::id()));
                #[cfg(target_os = "linux")]
                assert!(peer.process_start_time.is_some());
            }
            other => panic!("unexpected peer {other:?}"),
        }
    }

    /// A shipped client refuses a server of its own user, in words the app
    /// recognises and never as missing access.
    #[tokio::test]
    async fn an_agent_of_another_identity_is_refused_as_untrusted() {
        if nix::unistd::geteuid().is_root() {
            // Root is a trusted identity, so its own server is accepted.
            return;
        }
        let endpoint = Endpoint::unique("unix-untrusted");
        let _listener = dev_transport().bind(&endpoint).unwrap();
        let err = UnixSocketTransport::default()
            .connect(&endpoint)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            EndpointProblem::from_error_text(&err.to_string()),
            Some(EndpointProblem::Untrusted)
        );
        assert!(!crate::client::ClientError::from(err).is_access_denied());
    }

    #[tokio::test]
    async fn a_missing_socket_outside_flatpak_keeps_the_os_error() {
        let endpoint = Endpoint::unique("unix-missing");
        let err = dev_transport().connect(&endpoint).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(err.raw_os_error().is_some());
        assert_eq!(flatpak_endpoint(&endpoint), None);
    }

    #[test]
    fn only_a_missing_folder_in_a_flatpak_changes_the_connect_error() {
        let problem = |code, folder| {
            let flatpak = FlatpakEndpoint {
                overflow_uid: Some(65534),
                overflow_gid: Some(65534),
                agent_gid: None,
                folder,
            };
            let err = connect_error(io::Error::from_raw_os_error(code), Some(flatpak));
            EndpointProblem::from_error_text(&err.to_string())
        };
        let folder = |links| {
            Some(RunFolder {
                uid: 65534,
                gid: 65534,
                mode: 0o750,
                links,
            })
        };
        let missing = Some(EndpointProblem::FlatpakFolderMissing);
        assert_eq!(problem(nix::libc::ENOENT, None), missing);
        assert_eq!(problem(nix::libc::ENOENT, folder(0)), missing);
        assert_eq!(problem(nix::libc::ENOENT, folder(2)), None);
        assert_eq!(problem(nix::libc::EACCES, None), None);
        assert_eq!(problem(nix::libc::ECONNREFUSED, folder(2)), None);
    }

    #[test]
    fn a_link_in_place_of_the_folder_is_no_folder() {
        let base = PathBuf::from(Endpoint::unique("unix-folder").as_os_str());
        let link = base.with_extension("link");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o750)).unwrap();
        std::os::unix::fs::symlink(&base, &link).unwrap();
        let real = run_folder(&base.join("agent.sock"));
        let linked = run_folder(&link.join("agent.sock"));
        let absent = run_folder(&base.join("absent/agent.sock"));
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir(&base).unwrap();
        let real = real.unwrap();
        assert_eq!(real.uid, nix::unistd::geteuid().as_raw());
        assert_eq!(real.mode & 0o7777, 0o750);
        assert_eq!((linked, absent), (None, None));
    }

    #[tokio::test]
    async fn refuses_to_replace_non_socket_or_live_socket() {
        let endpoint = Endpoint::unique("unix-guard");
        let path = PathBuf::from(endpoint.as_os_str());
        std::fs::write(&path, b"not a socket").unwrap();
        assert!(dev_transport().bind(&endpoint).is_err());
        std::fs::remove_file(&path).unwrap();

        let _live = dev_transport().bind(&endpoint).unwrap();
        let err = dev_transport().bind(&endpoint).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn stale_socket_is_replaced() {
        let endpoint = Endpoint::unique("unix-stale");
        let path = PathBuf::from(endpoint.as_os_str());
        let stale = std::os::unix::net::UnixListener::bind(&path).unwrap();
        drop(stale); // file remains, nobody listening
        assert!(path.exists());
        let _listener = dev_transport().bind(&endpoint).unwrap();
    }
}
