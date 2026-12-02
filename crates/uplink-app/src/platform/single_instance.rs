//! Platform integration: single-instance guard and activation of the running instance.
//!
//! The first instance listens on a per-user local socket. A later launch sends it a
//! [`Request`] (show the window, optionally on a route) and exits.

use std::fmt;
use std::io;
use std::time::Duration;

use iced::{Subscription, Task};
use interprocess::local_socket::tokio::{Listener, Stream};
use interprocess::local_socket::traits::tokio::{Listener as _, Stream as _};
use interprocess::local_socket::{
    GenericFilePath, GenericNamespaced, ListenerOptions, Name, NameType, ToFsName, ToNsName,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use uplink_host::hostlog::HostLog;

use crate::features::Route;
use crate::shell::bridge::ReceiverSlot;
use crate::shell::ctx::AppCtx;
use crate::shell::startup::{route_from_name, route_name};

const SOCKET_STEM: &str = "dev.arcaneuplink.app";
const MAX_LINE: u64 = 256;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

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
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("State")
            .field("listening", &self.requests.is_some())
            .finish()
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Request(Request),
}

fn socket_name() -> io::Result<Name<'static>> {
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default();
    let user: String = user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let stem = format!("{SOCKET_STEM}.{user}");
    if GenericNamespaced::is_supported() {
        stem.to_ns_name::<GenericNamespaced>()
    } else {
        std::env::temp_dir()
            .join(format!("{stem}.sock"))
            .to_fs_name::<GenericFilePath>()
    }
}

fn listen(name: Name<'_>, overwrite: bool) -> io::Result<Listener> {
    ListenerOptions::new()
        .name(name)
        .try_overwrite(overwrite)
        .create_tokio()
}

enum Role {
    First(Listener),
    /// Another live instance owns the socket.
    Second,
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
            if Stream::connect(name()?).await.is_ok() {
                return Ok(Role::Second);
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
        stream.write_all(request.encode().as_bytes()).await?;
        stream.flush().await
    };
    tokio::time::timeout(IO_TIMEOUT, attempt)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

async fn accept_loop(listener: Listener, requests: mpsc::UnboundedSender<Request>) {
    loop {
        let stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(err) => {
                HostLog::record(format_args!("single-instance: accept failed: {err}"));
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
        };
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
    let launch = ctx.startup.args();
    match ctx.runtime.block_on(claim()) {
        Ok(Role::First(listener)) => {
            let (tx, rx) = mpsc::unbounded_channel();
            ctx.runtime.spawn(accept_loop(listener, tx));
            ctx.single_instance.requests = Some(ReceiverSlot::new(rx));
        }
        Ok(Role::Second) => {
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
    use super::*;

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
        tokio::spawn(accept_loop(listener, tx));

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
}
