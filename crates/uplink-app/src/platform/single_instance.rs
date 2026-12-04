//! Platform integration: single-instance guard and activation of the running instance.
//!
//! The first instance listens on a per-user local socket. A later launch sends it a
//! [`Request`] (show the window, optionally on a route) and exits.
//!
//! A launch with `--replace-pid` takes over instead: the running instance releases the socket
//! ([`State::release_for_replacement`]) and exits, while the new launch waits to claim it.

use std::fmt;
use std::future::Future;
use std::io;
use std::time::Duration;

use iced::{Subscription, Task};
use interprocess::local_socket::tokio::{Listener, Stream};
use interprocess::local_socket::traits::tokio::{Listener as _, Stream as _};
use interprocess::local_socket::{ListenerOptions, Name};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use uplink_host::hostlog::HostLog;

use crate::features::Route;
use crate::shell::bridge::ReceiverSlot;
use crate::shell::ctx::AppCtx;
use crate::shell::startup::{route_from_name, route_name};

const SOCKET_STEM: &str = "dev.arcaneuplink.app";
const MAX_LINE: u64 = 256;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a replacement launch waits for the previous instance to hand over and exit.
const REPLACE_LIMIT: Duration = Duration::from_secs(10);
const REPLACE_POLL: Duration = Duration::from_millis(200);

/// What a later launch asks the running instance to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    Show(Option<Route>),
}

impl Request {
    /// One line on the wire: `show` or `show <route>`.
    pub fn encode(self) -> String {
        match self {
            Self::Show(None) => "show\n".to_owned(),
            Self::Show(Some(route)) => format!("show {}\n", route_name(route)),
        }
    }

    /// An unknown route still shows the window; an unknown verb is rejected.
    pub fn decode(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        match parts.next()? {
            "show" => Some(Self::Show(parts.next().and_then(route_from_name))),
            _ => None,
        }
    }
}

/// Owned state, stored in `AppCtx`.
#[derive(Default)]
pub struct State {
    requests: Option<ReceiverSlot<Request>>,
    release: Option<oneshot::Sender<()>>,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("listening", &self.release.is_some())
            .finish()
    }
}

impl State {
    /// Stops listening so a launch started with `--replace-pid` can claim the socket. Call it
    /// only once that launch has started and this instance is about to exit: until then later
    /// launches are no longer redirected here. Returns whether a socket was held.
    pub fn release_for_replacement(&mut self) -> bool {
        let released = self.release.take().is_some_and(|tx| tx.send(()).is_ok());
        if released {
            HostLog::record(format_args!(
                "single-instance: releasing the socket for a replacement"
            ));
        }
        released
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Request(Request),
}

/// Per-user identity for the socket name, its access control and peer verification.
#[cfg(unix)]
mod os {
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::PathBuf;

    use interprocess::local_socket::traits::StreamCommon;
    use interprocess::local_socket::{GenericFilePath, ListenerOptions, Name, ToFsName};
    use interprocess::os::unix::local_socket::ListenerOptionsExt;

    use super::SOCKET_STEM;

    type Stream = interprocess::local_socket::tokio::Stream;

    pub fn user_key() -> io::Result<String> {
        Ok(std::fs::metadata("/proc/self")?.uid().to_string())
    }

    /// `$XDG_RUNTIME_DIR` when it belongs to this user, else a private 0700 directory.
    fn socket_dir(uid: u32) -> io::Result<PathBuf> {
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            if runtime.is_absolute() && std::fs::metadata(&runtime).is_ok_and(|m| m.uid() == uid) {
                return Ok(runtime);
            }
        }
        let dir = std::env::temp_dir().join(format!("{SOCKET_STEM}-{uid}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        let meta = std::fs::symlink_metadata(&dir)?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "socket directory is not private to this user",
            ));
        }
        Ok(dir)
    }

    pub fn socket_name(user: &str) -> io::Result<Name<'static>> {
        let uid = user
            .parse()
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        socket_dir(uid)?
            .join(format!("{SOCKET_STEM}.{user}.sock"))
            .to_fs_name::<GenericFilePath>()
    }

    pub fn restrict<'a>(
        options: ListenerOptions<'a>,
        _user: &str,
    ) -> io::Result<ListenerOptions<'a>> {
        Ok(options.mode(0o600))
    }

    /// Whether the peer runs as the same user.
    pub fn same_user(stream: &Stream, user: &str) -> bool {
        stream
            .peer_creds()
            .ok()
            .and_then(|creds| creds.euid())
            .is_some_and(|euid| euid.to_string() == user)
    }

    /// The listener side relies on the 0600 socket permissions as well.
    pub fn accept_peer_ok(stream: &Stream, user: &str) -> bool {
        same_user(stream, user)
    }

    pub fn process_alive(pid: u32) -> bool {
        std::path::Path::new("/proc").join(pid.to_string()).exists()
    }
}

#[cfg(windows)]
mod os {
    use std::io;

    use interprocess::local_socket::traits::StreamCommon;
    use interprocess::local_socket::{GenericNamespaced, ListenerOptions, Name, ToNsName};
    use interprocess::os::windows::local_socket::ListenerOptionsExt;
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, PSID, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::SOCKET_STEM;

    type Stream = interprocess::local_socket::tokio::Stream;

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by this module and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn token_sid(token: HANDLE) -> io::Result<String> {
        let mut len = 0u32;
        // SAFETY: a null buffer asks for the required size.
        unsafe {
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        }
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u8; len as usize];
        // SAFETY: `buffer` holds `len` writable bytes.
        unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                len,
                &mut len,
            )
        }
        .map_err(io::Error::other)?;
        // SAFETY: the buffer now holds a TOKEN_USER whose SID points into the same buffer.
        let sid: PSID = unsafe { buffer.as_ptr().cast::<TOKEN_USER>().read_unaligned() }
            .User
            .Sid;
        let mut text = windows::core::PWSTR::null();
        // SAFETY: `sid` is valid for the lifetime of `buffer`.
        unsafe { ConvertSidToStringSidW(sid, &mut text) }.map_err(io::Error::other)?;
        // SAFETY: on success `text` is a LocalAlloc'd, nul-terminated string.
        let value = unsafe { text.to_string() }.map_err(io::Error::other);
        // SAFETY: `text` was allocated by ConvertSidToStringSidW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        value
    }

    pub fn user_key() -> io::Result<String> {
        let mut token = HANDLE::default();
        // SAFETY: the current-process pseudo handle needs no closing.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .map_err(io::Error::other)?;
        let token = Handle(token);
        token_sid(token.0)
    }

    fn process_sid(pid: u32) -> io::Result<String> {
        // SAFETY: plain handle open; closed by `Handle`.
        let process = Handle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                .map_err(io::Error::other)?,
        );
        let mut token = HANDLE::default();
        // SAFETY: `process` is a valid process handle.
        unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) }
            .map_err(io::Error::other)?;
        let token = Handle(token);
        token_sid(token.0)
    }

    pub fn socket_name(user: &str) -> io::Result<Name<'static>> {
        format!("{SOCKET_STEM}.{user}").to_ns_name::<GenericNamespaced>()
    }

    /// Grants the pipe to the current user's SID only.
    pub fn restrict<'a>(
        options: ListenerOptions<'a>,
        user: &str,
    ) -> io::Result<ListenerOptions<'a>> {
        let sddl = U16CString::from_str(format!("D:P(A;;GA;;;{user})"))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(options.security_descriptor(SecurityDescriptor::deserialize(&sddl)?))
    }

    /// Whether the process on the other end of the pipe runs as this user.
    pub fn same_user(stream: &Stream, user: &str) -> bool {
        stream
            .peer_creds()
            .ok()
            .and_then(|creds| creds.pid())
            .and_then(|pid| process_sid(pid).ok())
            .is_some_and(|sid| sid == user)
    }

    /// A client may exit before it is inspected, so the pipe ACL is what gates this side.
    pub fn accept_peer_ok(_stream: &Stream, _user: &str) -> bool {
        true
    }

    /// A process that cannot be opened for lack of access still exists.
    pub fn process_alive(pid: u32) -> bool {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{WaitForSingleObject, PROCESS_SYNCHRONIZE};

        // SAFETY: plain handle open; closed by `Handle`.
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(process) => {
                let process = Handle(process);
                // SAFETY: `process` is a valid handle opened with SYNCHRONIZE.
                let state = unsafe { WaitForSingleObject(process.0, 0) };
                state == WAIT_TIMEOUT
            }
            Err(err) => err.code() == ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

fn socket_name() -> io::Result<Name<'static>> {
    os::socket_name(&os::user_key()?)
}

fn listen(name: Name<'_>, overwrite: bool) -> io::Result<Listener> {
    let options = ListenerOptions::new().name(name).try_overwrite(overwrite);
    os::restrict(options, &os::user_key()?)?.create_tokio()
}

enum Role<L = Listener> {
    First(L),
    /// Another live instance owns the socket.
    Second,
}

/// What a replacement launch ends up with.
#[derive(Debug, PartialEq, Eq)]
enum Takeover<L> {
    /// This launch owns the socket.
    Claimed(L),
    /// Another live instance keeps the socket; forward to it and exit.
    Defer,
}

impl<L> From<Role<L>> for Takeover<L> {
    fn from(role: Role<L>) -> Self {
        match role {
            Role::First(listener) => Self::Claimed(listener),
            Role::Second => Self::Defer,
        }
    }
}

/// Bounded wait of a replacement launch for the previous instance to release the socket.
#[derive(Debug, Clone, Copy)]
struct ReplaceWait {
    limit: Duration,
    poll: Duration,
}

impl ReplaceWait {
    const DEFAULT: Self = Self {
        limit: REPLACE_LIMIT,
        poll: REPLACE_POLL,
    };

    /// Polls `claim` until it owns the socket, then waits for the previous instance to finish
    /// exiting so its tray icon, docked widgets and saved state are gone before this launch
    /// builds its own. Defers when the socket is still held after the limit, or right away when
    /// it is held although the previous instance had already exited. A claim error that persists
    /// past the limit is returned.
    async fn run<L, C, CF, A, P, PF>(
        self,
        mut claim: C,
        mut previous_alive: A,
        mut pause: P,
    ) -> io::Result<Takeover<L>>
    where
        C: FnMut() -> CF,
        CF: Future<Output = io::Result<Role<L>>>,
        A: FnMut() -> bool,
        P: FnMut(Duration) -> PF,
        PF: Future<Output = ()>,
    {
        let mut waited = Duration::ZERO;
        loop {
            // Sampled before claiming: an owner that exits mid-claim is not mistaken for a
            // third instance.
            let alive = previous_alive();
            let expired = waited >= self.limit;
            match claim().await {
                Ok(Role::First(listener)) => {
                    while waited < self.limit && previous_alive() {
                        pause(self.poll).await;
                        waited += self.poll;
                    }
                    return Ok(Takeover::Claimed(listener));
                }
                Ok(Role::Second) if !alive || expired => return Ok(Takeover::Defer),
                Err(err) if expired => return Err(err),
                Ok(Role::Second) | Err(_) => {}
            }
            pause(self.poll).await;
            waited += self.poll;
        }
    }
}

/// Whether creating the listener failed because another listener already holds the name.
/// Windows reports an existing first pipe instance as access denied, not "address in use".
fn name_taken(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::AddrInUse
        || (cfg!(windows) && err.kind() == io::ErrorKind::PermissionDenied)
}

async fn claim() -> io::Result<Role> {
    claim_name(socket_name).await
}

async fn claim_name(name: impl Fn() -> io::Result<Name<'static>>) -> io::Result<Role> {
    match listen(name()?, false) {
        Ok(listener) => Ok(Role::First(listener)),
        Err(err) if name_taken(&err) => {
            if let Ok(stream) = Stream::connect(name()?).await {
                return if os::same_user(&stream, &os::user_key()?) {
                    Ok(Role::Second)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "the socket is held by another user",
                    ))
                };
            }
            // The owner is gone and left its socket behind.
            listen(name()?, true).map(Role::First)
        }
        Err(err) => Err(err),
    }
}

async fn send(request: Request) -> io::Result<()> {
    send_to(socket_name()?, request).await
}

async fn send_to(name: Name<'static>, request: Request) -> io::Result<()> {
    let attempt = async {
        let mut stream = Stream::connect(name).await?;
        if !os::same_user(&stream, &os::user_key()?) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        stream.write_all(request.encode().as_bytes()).await?;
        stream.flush().await
    };
    tokio::time::timeout(IO_TIMEOUT, attempt)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// Serves requests until `release` fires or its sender is dropped, then drops the listener so
/// the socket name is free.
async fn accept_loop(
    listener: Listener,
    requests: mpsc::UnboundedSender<Request>,
    mut release: oneshot::Receiver<()>,
) {
    let Ok(user) = os::user_key() else {
        return;
    };
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = &mut release => return,
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(err) => {
                HostLog::record(format_args!("single-instance: accept failed: {err}"));
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
        };
        if !os::accept_peer_ok(&stream, &user) {
            HostLog::record(format_args!(
                "single-instance: rejected a peer of another user"
            ));
            continue;
        }
        let requests = requests.clone();
        tokio::spawn(async move {
            let mut line = String::new();
            let mut reader = BufReader::new(tokio::io::AsyncReadExt::take(stream, MAX_LINE));
            let read = tokio::time::timeout(IO_TIMEOUT, reader.read_line(&mut line)).await;
            if matches!(read, Ok(Ok(n)) if n > 0) {
                if let Some(request) = Request::decode(&line) {
                    let _ = requests.send(request);
                }
            }
        });
    }
}

/// Runs once after the shell context exists. A second instance forwards its request and exits
/// the process here, before any window is revealed.
pub fn init(ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    // Unit tests build many shells in one process and may run beside a real
    // app; claiming the guard would make the test binary exit silently.
    if cfg!(test) {
        return Task::none();
    }
    let launch = ctx.startup.args();
    let previous = launch.replace_pid.filter(|pid| *pid != std::process::id());
    let takeover = match previous {
        Some(pid) => {
            HostLog::record(format_args!("single-instance: taking over from pid {pid}"));
            ctx.runtime.block_on(ReplaceWait::DEFAULT.run(
                claim,
                || os::process_alive(pid),
                tokio::time::sleep,
            ))
        }
        None => ctx.runtime.block_on(claim()).map(Takeover::from),
    };
    match takeover {
        Ok(Takeover::Claimed(listener)) => {
            let (tx, rx) = mpsc::unbounded_channel();
            let (release, released) = oneshot::channel();
            ctx.runtime.spawn(accept_loop(listener, tx, released));
            ctx.single_instance.requests = Some(ReceiverSlot::new(rx));
            ctx.single_instance.release = Some(release);
        }
        Ok(Takeover::Defer) => {
            let request = Request::Show(launch.route);
            let sent = ctx.runtime.block_on(send(request));
            HostLog::record(format_args!(
                "exit: another instance is running - forwarded {request:?} ({})",
                sent.map_or_else(|err| err.to_string(), |()| "ok".to_owned())
            ));
            std::process::exit(0);
        }
        Err(err) => HostLog::record(format_args!(
            "single-instance: guard unavailable, continuing without it: {err}"
        )),
    }
    Task::none()
}

pub fn subscription(ctx: &AppCtx) -> Subscription<Message> {
    ctx.single_instance
        .requests
        .as_ref()
        .map_or_else(Subscription::none, |slot| {
            slot.subscription().map(Message::Request)
        })
}

pub fn update(message: Message, _ctx: &mut AppCtx) -> Task<crate::shell::Message> {
    match message {
        Message::Request(Request::Show(route)) => {
            let show = Task::done(crate::shell::Message::ShowMain);
            match route {
                Some(route) => {
                    Task::batch([show, Task::done(crate::shell::Message::Navigate(route))])
                }
                None => show,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use interprocess::local_socket::{
        GenericFilePath, GenericNamespaced, NameType, ToFsName, ToNsName,
    };

    use super::*;

    #[test]
    fn the_user_key_comes_from_the_os_identity_not_the_environment() {
        let key = os::user_key().expect("user key");
        assert!(!key.is_empty());
        if cfg!(windows) {
            assert!(key.starts_with("S-1-"), "{key}");
        } else {
            assert!(key.chars().all(|c| c.is_ascii_digit()), "{key}");
        }
        assert_eq!(os::user_key().expect("stable"), key);
    }

    #[test]
    fn second_instance_message_decodes_to_the_route() {
        let line = Request::Show(Some(Route::Alerts)).encode();
        assert_eq!(line, "show alerts\n");
        assert_eq!(
            Request::decode(&line),
            Some(Request::Show(Some(Route::Alerts)))
        );
        assert_eq!(Request::decode("show\n"), Some(Request::Show(None)));
        assert_eq!(Request::decode("show bogus\n"), Some(Request::Show(None)));
        assert_eq!(Request::decode("quit\n"), None);
        assert_eq!(Request::decode(""), None);
    }

    fn unique_name(tag: &str) -> io::Result<Name<'static>> {
        let stem = format!("{SOCKET_STEM}.test.{tag}.{}", std::process::id());
        if GenericNamespaced::is_supported() {
            stem.to_ns_name::<GenericNamespaced>()
        } else {
            std::env::temp_dir()
                .join(format!("{stem}.sock"))
                .to_fs_name::<GenericFilePath>()
        }
    }

    #[tokio::test]
    async fn a_second_claim_defers_to_the_running_listener() {
        let name = || unique_name("claim");
        let first = claim_name(name).await.expect("first claim");
        assert!(matches!(first, Role::First(_)));
        let second = claim_name(name).await.expect("second claim");
        assert!(matches!(second, Role::Second));
        drop(first);
    }

    #[tokio::test]
    async fn a_forwarded_request_reaches_the_running_instance() {
        let name = || unique_name("forward");
        let Role::First(listener) = claim_name(name).await.expect("first claim") else {
            panic!("expected to own the socket");
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_release, released) = oneshot::channel();
        tokio::spawn(accept_loop(listener, tx, released));

        assert!(matches!(
            claim_name(name).await.expect("second claim"),
            Role::Second
        ));
        let request = Request::Show(Some(Route::Events));
        send_to(name().expect("name"), request)
            .await
            .expect("forward");
        let received = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        assert_eq!(received.expect("request in time"), Some(request));
    }

    #[test]
    fn a_normal_second_launch_defers_and_forwards_its_route() {
        let launch = crate::shell::startup::LaunchArgs::parse(["--route", "network"]);
        assert_eq!(launch.replace_pid, None);
        assert_eq!(Takeover::from(Role::<()>::Second), Takeover::Defer);
        assert_eq!(Takeover::from(Role::First(())), Takeover::Claimed(()));
        assert_eq!(
            Request::Show(launch.route).encode(),
            "show network\n".to_owned()
        );
    }

    #[tokio::test]
    async fn a_claim_succeeds_once_the_owner_releases_for_replacement() {
        let name = || unique_name("replace");
        let Role::First(listener) = claim_name(name).await.expect("first claim") else {
            panic!("expected to own the socket");
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let (release, released) = oneshot::channel();
        let owner = tokio::spawn(accept_loop(listener, tx, released));
        let mut state = State {
            requests: None,
            release: Some(release),
        };

        assert!(matches!(
            claim_name(name).await.expect("claim while held"),
            Role::Second
        ));
        assert!(state.release_for_replacement());
        assert!(!state.release_for_replacement());
        tokio::time::timeout(Duration::from_secs(5), owner)
            .await
            .expect("accept loop stops")
            .expect("accept loop task");

        let wait = ReplaceWait {
            limit: Duration::from_secs(5),
            poll: Duration::from_millis(50),
        };
        // The owner counts as alive until the claim lands, so a briefly lingering pipe instance
        // is retried rather than deferred to.
        let claimed = &Cell::new(false);
        let takeover = wait
            .run(
                || async move {
                    let role = claim_name(name).await;
                    claimed.set(matches!(role, Ok(Role::First(_))));
                    role
                },
                || !claimed.get(),
                tokio::time::sleep,
            )
            .await
            .expect("claim after release");
        assert!(matches!(takeover, Takeover::Claimed(_)));
    }

    /// Fake clock and owner for [`ReplaceWait`]: the owner holds the socket until
    /// `released_after` pauses and its process exits after `exits_after` pauses.
    struct FakeOwner {
        pauses: Cell<u32>,
        claims: Cell<u32>,
        released_after: u32,
        exits_after: u32,
        fail_claims: bool,
    }

    impl FakeOwner {
        const WAIT: ReplaceWait = ReplaceWait {
            limit: Duration::from_secs(10),
            poll: Duration::from_millis(200),
        };

        fn new(released_after: u32, exits_after: u32) -> Self {
            Self {
                pauses: Cell::new(0),
                claims: Cell::new(0),
                released_after,
                exits_after,
                fail_claims: false,
            }
        }

        async fn run(&self) -> io::Result<Takeover<()>> {
            Self::WAIT
                .run(
                    || {
                        self.claims.set(self.claims.get() + 1);
                        std::future::ready(if self.fail_claims {
                            Err(io::ErrorKind::PermissionDenied.into())
                        } else if self.pauses.get() >= self.released_after {
                            Ok(Role::First(()))
                        } else {
                            Ok(Role::Second)
                        })
                    },
                    || self.pauses.get() < self.exits_after,
                    |_| {
                        self.pauses.set(self.pauses.get() + 1);
                        std::future::ready(())
                    },
                )
                .await
        }
    }

    #[tokio::test]
    async fn the_replacement_claims_after_release_and_waits_for_the_owner_to_exit() {
        let owner = FakeOwner::new(3, 5);
        assert_eq!(owner.run().await.expect("takeover"), Takeover::Claimed(()));
        assert_eq!(owner.claims.get(), 4);
        assert_eq!(owner.pauses.get(), 5);
    }

    #[tokio::test]
    async fn a_held_socket_defers_after_the_limit() {
        let owner = FakeOwner::new(u32::MAX, u32::MAX);
        assert_eq!(owner.run().await.expect("takeover"), Takeover::Defer);
        assert_eq!(owner.pauses.get(), 50);
        assert_eq!(owner.claims.get(), 51);
    }

    #[tokio::test]
    async fn a_socket_held_after_the_owner_exited_defers_at_once() {
        let owner = FakeOwner::new(u32::MAX, 0);
        assert_eq!(owner.run().await.expect("takeover"), Takeover::Defer);
        assert_eq!(owner.pauses.get(), 0);
    }

    #[tokio::test]
    async fn an_owner_that_never_exits_does_not_block_a_claimed_takeover() {
        let owner = FakeOwner::new(0, u32::MAX);
        assert_eq!(owner.run().await.expect("takeover"), Takeover::Claimed(()));
        assert_eq!(owner.pauses.get(), 50);
    }

    #[tokio::test]
    async fn a_persistent_claim_error_is_returned_after_the_limit() {
        let owner = FakeOwner {
            fail_claims: true,
            ..FakeOwner::new(0, u32::MAX)
        };
        let err = owner.run().await.expect_err("claim keeps failing");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(owner.pauses.get(), 50);
    }

    #[test]
    fn this_process_is_alive() {
        assert!(os::process_alive(std::process::id()));
    }
}
