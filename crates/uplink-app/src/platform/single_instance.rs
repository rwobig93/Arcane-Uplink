//! Platform integration: single-instance guard and activation of the running instance.
//!
//! The first instance listens on a per-user local socket. A later launch sends it a
//! [`Request`] (show the window, optionally on a route) and exits.
//!
//! A launch with `--replace-pid` takes over instead: the running instance releases the socket
//! ([`State::release_for_replacement`] or [`hand_over`]) and exits, while the new launch waits to
//! claim it.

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
use uplink_host::paths::APP_IDENTIFIER;

use crate::shell::bridge::ReceiverSlot;
use crate::shell::ctx::AppCtx;
use crate::shell::destination::Destination;

const SOCKET_STEM: &str = APP_IDENTIFIER;
const MAX_LINE: u64 = 256;
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a replacement launch waits for the previous instance to hand over and exit.
const REPLACE_LIMIT: Duration = Duration::from_secs(10);
const REPLACE_POLL: Duration = Duration::from_millis(200);
/// How long the previous instance waits for a running replacement to claim the socket; covers
/// the replacement's start-up before it reaches the single-instance check.
const HANDOVER_LIMIT: Duration = Duration::from_secs(20);

/// Stops the accept loop; it acknowledges once its listener is closed.
type Release = oneshot::Sender<oneshot::Sender<()>>;

/// What a later launch asks the running instance to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Show(Option<Destination>),
}

impl Request {
    /// One line on the wire: `show` or `show <route>[/<tab>][?<key>=<value>&...]`, values
    /// percent-encoded so the line has no whitespace inside it.
    pub fn encode(&self) -> String {
        match self {
            Self::Show(None) => "show\n".to_owned(),
            Self::Show(Some(destination)) => format!("show {}\n", destination.encode()),
        }
    }

    /// An unknown route still shows the window; an unknown verb is rejected.
    pub fn decode(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        match parts.next()? {
            "show" => Some(Self::Show(parts.next().and_then(Destination::parse))),
            _ => None,
        }
    }
}

/// Owned state, stored in `AppCtx`.
#[derive(Default)]
pub struct State {
    requests: Option<ReceiverSlot<Request>>,
    release: Option<Release>,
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
        let released = self
            .release
            .take()
            .is_some_and(|tx| tx.send(oneshot::channel().0).is_ok());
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

/// The process on the other end of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerProcess {
    Pid(u32),
    /// Runs in a pid namespace this process cannot see into, so the kernel reports pid 0. Two
    /// Flatpak sandboxes of the app see each other this way.
    OtherNamespace,
}

impl PeerProcess {
    fn from_pid(pid: u32) -> Self {
        match pid {
            0 => Self::OtherNamespace,
            pid => Self::Pid(pid),
        }
    }

    /// Whether this is a process other than `me`. A process always sees its own pid, so a hidden
    /// one is never `me`.
    fn is_other_than(self, me: u32) -> bool {
        self != Self::Pid(me)
    }
}

/// Per-user identity for the socket name, its access control and peer verification.
#[cfg(unix)]
mod os {
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::PathBuf;

    use interprocess::local_socket::{GenericFilePath, ListenerOptions, Name, ToFsName};
    use interprocess::os::unix::local_socket::ListenerOptionsExt;
    use tokio::net::unix::UCred;

    use super::{PeerProcess, SOCKET_STEM};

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

    /// Read through tokio, because `interprocess` reports an error for a peer with pid 0, which
    /// is every peer in another Flatpak sandbox. Without credentials the kernel reports the uid
    /// -1, which no user has.
    fn peer_cred(stream: &Stream) -> io::Result<UCred> {
        let Stream::UdSocket(socket) = stream;
        socket.inner().peer_cred()
    }

    /// Whether the peer runs as the same user.
    pub fn same_user(stream: &Stream, user: &str) -> bool {
        peer_cred(stream).is_ok_and(|cred| cred.uid().to_string() == user)
    }

    /// The listener side relies on the 0600 socket permissions as well.
    pub fn accept_peer_ok(stream: &Stream, user: &str) -> bool {
        same_user(stream, user)
    }

    pub fn peer_process(stream: &Stream) -> Option<PeerProcess> {
        let pid = peer_cred(stream).ok()?.pid()?;
        u32::try_from(pid).ok().map(PeerProcess::from_pid)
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
    use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    use windows::Win32::System::Threading::OpenProcess;

    use super::{PeerProcess, SOCKET_STEM};
    use crate::platform::elevation::{sid_string, Elevation};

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

    pub fn user_key() -> io::Result<String> {
        Elevation::current_user_sid()
    }

    /// Owner SID of the pipe behind a client stream.
    pub fn pipe_owner(stream: &Stream) -> io::Result<String> {
        use std::os::windows::io::{AsHandle, AsRawHandle};

        let Stream::NamedPipe(pipe) = stream;
        let handle = HANDLE(pipe.inner().as_handle().as_raw_handle());
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `handle` stays open for the call; `owner` points into `descriptor`.
        unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                Some(&mut descriptor),
            )
        }
        .ok()
        .map_err(io::Error::other)?;
        let sid = sid_string(owner);
        // SAFETY: `descriptor` was allocated by GetSecurityInfo and `owner` is not used after.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
        sid
    }

    pub fn socket_name(user: &str) -> io::Result<Name<'static>> {
        format!("{SOCKET_STEM}.{user}").to_ns_name::<GenericNamespaced>()
    }

    /// The pipe is owned by and granted to the current user only. Its explicit medium integrity
    /// label keeps a pipe created by an elevated instance within reach of a later non-elevated
    /// launch, which would otherwise be refused and run unguarded.
    pub fn restrict<'a>(
        options: ListenerOptions<'a>,
        user: &str,
    ) -> io::Result<ListenerOptions<'a>> {
        let sddl = U16CString::from_str(format!("O:{user}D:P(A;;GA;;;{user})S:(ML;;NW;;;ME)"))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(options.security_descriptor(SecurityDescriptor::deserialize(&sddl)?))
    }

    /// Whether the pipe on the other end belongs to this user. The pipe owner is checked rather
    /// than the server's token, which a non-elevated client cannot open when the server is
    /// elevated; only this user or an administrator can make this user a pipe's owner.
    pub fn same_user(stream: &Stream, user: &str) -> bool {
        pipe_owner(stream).is_ok_and(|sid| sid == user)
    }

    /// A client may exit before it is inspected, so the pipe ACL is what gates this side.
    pub fn accept_peer_ok(_stream: &Stream, _user: &str) -> bool {
        true
    }

    pub fn peer_process(stream: &Stream) -> Option<PeerProcess> {
        stream.peer_creds().ok()?.pid().map(PeerProcess::from_pid)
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

/// How handing the socket to a replacement launch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    /// Another instance of this user owns the socket, or this one held none: it can exit.
    Done,
    /// The replacement did not take the socket over; this instance keeps running.
    Abandoned,
}

/// Bounded wait of the previous instance for its replacement to claim the released socket.
#[derive(Debug, Clone, Copy)]
struct HandoverWait {
    limit: Duration,
    poll: Duration,
}

impl HandoverWait {
    const DEFAULT: Self = Self {
        limit: HANDOVER_LIMIT,
        poll: REPLACE_POLL,
    };

    /// Polls `taken` until another instance listens on the socket, then defers to it. Claims
    /// the socket back through `reclaim` when the replacement has exited or the limit passed;
    /// a replacement that claims it in the meantime is still deferred to.
    async fn run<L, T, TF, A, C, CF, P, PF>(
        self,
        mut taken: T,
        mut successor_alive: A,
        mut reclaim: C,
        mut pause: P,
    ) -> io::Result<Takeover<L>>
    where
        T: FnMut() -> TF,
        TF: Future<Output = bool>,
        A: FnMut() -> bool,
        C: FnMut() -> CF,
        CF: Future<Output = io::Result<Role<L>>>,
        P: FnMut(Duration) -> PF,
        PF: Future<Output = ()>,
    {
        let mut waited = Duration::ZERO;
        loop {
            // Sampled before probing: a replacement that claims and then exits has still
            // taken over.
            let alive = successor_alive();
            if taken().await {
                return Ok(Takeover::Defer);
            }
            if !alive || waited >= self.limit {
                return reclaim().await.map(Takeover::from);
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

/// The process of this user that listens on `name`, if one answers.
async fn listener_process(name: Name<'static>) -> Option<PeerProcess> {
    let probe = async {
        let user = os::user_key().ok()?;
        let stream = Stream::connect(name).await.ok()?;
        if os::same_user(&stream, &user) {
            os::peer_process(&stream)
        } else {
            None
        }
    };
    tokio::time::timeout(IO_TIMEOUT, probe).await.ok().flatten()
}

/// Serves requests until `release` fires or its sender is dropped, then drops the listener so
/// the socket name is free and acknowledges the release.
async fn accept_loop(
    listener: Listener,
    requests: mpsc::UnboundedSender<Request>,
    mut release: oneshot::Receiver<oneshot::Sender<()>>,
) {
    let Ok(user) = os::user_key() else {
        return;
    };
    let ack = loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            ack = &mut release => break ack.ok(),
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
    };
    drop(listener);
    if let Some(ack) = ack {
        let _ = ack.send(());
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
            let request = Request::Show(launch.route.clone());
            let sent = ctx.runtime.block_on(send(request.clone()));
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

/// Releases the socket to a launch started with `--replace-pid` and resolves once another
/// instance of this user listens on it, so this instance never exits before its replacement
/// holds the guard. When `successor_alive` turns false or the replacement does not claim the
/// socket within the limit, this instance claims it back and resolves to
/// [`Handover::Abandoned`].
pub fn hand_over(
    ctx: &mut AppCtx,
    successor_alive: impl FnMut() -> bool + Send + 'static,
) -> Task<Handover> {
    let Some(release) = ctx.single_instance.release.take() else {
        return Task::done(Handover::Done);
    };
    HostLog::record(format_args!("single-instance: handing the socket over"));
    let (ack, closed) = oneshot::channel();
    // A failed send means the accept loop is already gone and `closed` resolves at once.
    let _ = release.send(ack);
    // Ready in case the socket is claimed back.
    let (tx, rx) = mpsc::unbounded_channel();
    let (release, released) = oneshot::channel();
    ctx.single_instance.requests = Some(ReceiverSlot::new(rx));
    ctx.single_instance.release = Some(release);
    let me = std::process::id();
    let wait = async move {
        let _ = closed.await;
        let outcome = HandoverWait::DEFAULT
            .run(
                || async move {
                    match socket_name() {
                        Ok(name) => listener_process(name)
                            .await
                            .is_some_and(|process| process.is_other_than(me)),
                        Err(_) => false,
                    }
                },
                successor_alive,
                claim,
                tokio::time::sleep,
            )
            .await;
        match outcome {
            Ok(Takeover::Defer) => {
                HostLog::record(format_args!(
                    "single-instance: the replacement owns the socket"
                ));
                Handover::Done
            }
            Ok(Takeover::Claimed(listener)) => {
                HostLog::record(format_args!(
                    "single-instance: the replacement did not take over; socket claimed back"
                ));
                tokio::spawn(accept_loop(listener, tx, released));
                Handover::Abandoned
            }
            Err(err) => {
                HostLog::record(format_args!(
                    "single-instance: the replacement did not take over; continuing without the guard: {err}"
                ));
                Handover::Abandoned
            }
        }
    };
    let handle = ctx.runtime.spawn(wait);
    Task::perform(
        async move { handle.await.unwrap_or(Handover::Abandoned) },
        std::convert::identity,
    )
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
        Message::Request(Request::Show(destination)) => {
            let show = Task::done(crate::shell::Message::ShowMain);
            match destination {
                Some(destination) => Task::batch([
                    show,
                    Task::done(crate::shell::Message::NavigateDestination(destination)),
                ]),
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
    use crate::features::Route;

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
        #[cfg(windows)]
        assert_eq!(
            crate::platform::elevation::Elevation::current_user_sid().expect("sid"),
            key
        );
    }

    #[test]
    fn second_instance_message_decodes_to_the_route() {
        let line = Request::Show(Some(Route::Alerts.into())).encode();
        assert_eq!(line, "show alerts\n");
        assert_eq!(
            Request::decode(&line),
            Some(Request::Show(Some(Route::Alerts.into())))
        );
        assert_eq!(Request::decode("show\n"), Some(Request::Show(None)));
        assert_eq!(Request::decode("show bogus\n"), Some(Request::Show(None)));
        assert_eq!(Request::decode("quit\n"), None);
        assert_eq!(Request::decode(""), None);
    }

    #[test]
    fn second_instance_message_carries_an_optional_tab() {
        let destination = Destination::parse("events/types").expect("destination");
        let line = Request::Show(Some(destination.clone())).encode();
        assert_eq!(line, "show events/types\n");
        assert_eq!(
            Request::decode(&line),
            Some(Request::Show(Some(destination.clone())))
        );
        assert_eq!(
            Request::decode("show events/nope\n"),
            Some(Request::Show(Some(Route::Events.into())))
        );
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
        let request = Request::Show(Destination::parse("events/types"));
        send_to(name().expect("name"), request.clone())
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
    fn a_listener_in_another_sandbox_counts_as_another_instance() {
        let me = std::process::id();
        assert!(!PeerProcess::from_pid(me).is_other_than(me));
        assert!(PeerProcess::from_pid(me + 1).is_other_than(me));
        assert_eq!(PeerProcess::from_pid(0), PeerProcess::OtherNamespace);
        assert!(PeerProcess::from_pid(0).is_other_than(me));
    }

    #[test]
    fn this_process_is_alive() {
        assert!(os::process_alive(std::process::id()));
    }

    #[tokio::test]
    async fn a_release_is_acknowledged_only_once_the_name_is_free() {
        let name = || unique_name("ack");
        let Role::First(listener) = claim_name(name).await.expect("first claim") else {
            panic!("expected to own the socket");
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let (release, released) = oneshot::channel();
        tokio::spawn(accept_loop(listener, tx, released));
        assert_eq!(
            listener_process(name().expect("name")).await,
            Some(PeerProcess::Pid(std::process::id()))
        );

        let (ack, closed) = oneshot::channel();
        release.send(ack).expect("accept loop running");
        tokio::time::timeout(Duration::from_secs(5), closed)
            .await
            .expect("acknowledged in time")
            .expect("acknowledged");
        assert_eq!(listener_process(name().expect("name")).await, None);
        let reclaimed = listen(name().expect("name"), false).expect("name is free");
        drop(reclaimed);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn the_pipe_is_owned_by_the_user_and_labelled_medium_integrity() {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use windows::Win32::Foundation::{LocalFree, HANDLE, HLOCAL};
        use windows::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
            SE_KERNEL_OBJECT,
        };
        use windows::Win32::Security::{LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

        let name = || unique_name("label");
        let Role::First(_listener) = claim_name(name).await.expect("first claim") else {
            panic!("expected to own the socket");
        };
        let stream = Stream::connect(name().expect("name"))
            .await
            .expect("connect");
        let user = os::user_key().expect("user");
        assert_eq!(os::pipe_owner(&stream).expect("owner"), user);
        assert!(os::same_user(&stream, &user));
        assert_eq!(
            os::peer_process(&stream),
            Some(PeerProcess::Pid(std::process::id()))
        );

        let Stream::NamedPipe(pipe) = &stream;
        let handle = HANDLE(pipe.inner().as_handle().as_raw_handle());
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        let mut text = windows::core::PWSTR::null();
        // SAFETY: test-only reads of the pipe's label into buffers freed below.
        let sddl = unsafe {
            GetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                LABEL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                Some(&mut descriptor),
            )
            .ok()
            .expect("label");
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                LABEL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .expect("sddl");
            let sddl = text.to_string().expect("utf-16");
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            sddl
        };
        assert!(sddl.contains("(ML;;NW;;;ME)"), "{sddl}");
    }

    /// Fake clock, probe and replacement for [`HandoverWait`]: the replacement claims the
    /// socket after `claimed_after` pauses and exits after `exits_after` pauses.
    struct FakeHandover {
        pauses: Cell<u32>,
        reclaims: Cell<u32>,
        claimed_after: u32,
        exits_after: u32,
        reclaim_finds_it_taken: bool,
    }

    impl FakeHandover {
        const WAIT: HandoverWait = HandoverWait {
            limit: Duration::from_secs(20),
            poll: Duration::from_millis(200),
        };

        fn new(claimed_after: u32, exits_after: u32) -> Self {
            Self {
                pauses: Cell::new(0),
                reclaims: Cell::new(0),
                claimed_after,
                exits_after,
                reclaim_finds_it_taken: false,
            }
        }

        async fn run(&self) -> io::Result<Takeover<()>> {
            Self::WAIT
                .run(
                    || std::future::ready(self.pauses.get() >= self.claimed_after),
                    || self.pauses.get() < self.exits_after,
                    || {
                        self.reclaims.set(self.reclaims.get() + 1);
                        std::future::ready(Ok(if self.reclaim_finds_it_taken {
                            Role::Second
                        } else {
                            Role::First(())
                        }))
                    },
                    |_| {
                        self.pauses.set(self.pauses.get() + 1);
                        std::future::ready(())
                    },
                )
                .await
        }
    }

    #[tokio::test]
    async fn the_previous_instance_defers_once_the_replacement_listens() {
        let handover = FakeHandover::new(4, u32::MAX);
        assert_eq!(handover.run().await.expect("handover"), Takeover::Defer);
        assert_eq!(handover.pauses.get(), 4);
        assert_eq!(handover.reclaims.get(), 0);
    }

    #[tokio::test]
    async fn a_replacement_that_exits_first_makes_the_previous_instance_reclaim() {
        let handover = FakeHandover::new(u32::MAX, 3);
        assert_eq!(
            handover.run().await.expect("handover"),
            Takeover::Claimed(())
        );
        assert_eq!(handover.pauses.get(), 3);
        assert_eq!(handover.reclaims.get(), 1);
    }

    #[tokio::test]
    async fn a_replacement_that_never_claims_is_given_up_after_the_limit() {
        let handover = FakeHandover::new(u32::MAX, u32::MAX);
        assert_eq!(
            handover.run().await.expect("handover"),
            Takeover::Claimed(())
        );
        assert_eq!(handover.pauses.get(), 100);
        assert_eq!(handover.reclaims.get(), 1);
    }

    #[tokio::test]
    async fn a_claim_racing_the_reclaim_still_counts_as_handed_over() {
        let handover = FakeHandover {
            reclaim_finds_it_taken: true,
            ..FakeHandover::new(u32::MAX, 0)
        };
        assert_eq!(handover.run().await.expect("handover"), Takeover::Defer);
        assert_eq!(handover.reclaims.get(), 1);
    }

    #[test]
    fn handing_over_without_a_held_socket_is_done_at_once() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut ctx = AppCtx::detached(runtime.handle().clone());
        let _ = hand_over(&mut ctx, || true);
        assert!(ctx.single_instance.release.is_none());
        assert!(ctx.single_instance.requests.is_none());
    }
}
