use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::time::Instant;
use uplink_core::collector::PrivilegeMode;
use uplink_core::tier::PermissionTier;
use uplink_proto::agent;
use uplink_proto::envelope::{Request, Subscribe};
use uplink_proto::handshake::{client_handshake, ClientHello};
use uplink_proto::transport::{PeerCredentials, WindowsPeer};

use super::*;
use crate::authz::Authorizer;
use crate::dispatch::PillarService;

const WRITE_TIMEOUT: Duration = Duration::from_millis(300);
/// Scheduling allowance on top of [`WRITE_TIMEOUT`] for a loaded test host.
const SLACK: Duration = Duration::from_secs(5);
const PUSHED_EVENTS: usize = 1000;
/// Small enough that a client that never reads blocks the agent's writer
/// long before the pushed events are written.
const PIPE_BUFFER: usize = 1024;

struct AllowAll;

#[async_trait]
impl Authorizer for AllowAll {
    async fn admit(&self, _peer: &PeerCredentials) -> AuthzDecision {
        AuthzDecision::Allow
    }

    async fn authorize(&self, _peer: &PeerCredentials, _required: PermissionTier) -> AuthzDecision {
        AuthzDecision::Allow
    }
}

/// Every subscription pushes [`PUSHED_EVENTS`] status events and records
/// when the session drops its stream. `Configure` requests never finish and
/// hold `held` while they run; `Read` requests answer at once.
#[derive(Default)]
struct Probe {
    streams_ended: AtomicUsize,
    held: Arc<()>,
}

fn status() -> agent::AgentStatus {
    agent::AgentStatus {
        agent_version: "0.0.0-test".into(),
        protocol_version: 1,
        uptime_secs: 1,
        privilege_mode: PrivilegeMode::Degraded,
        paused: false,
        collectors: vec![],
    }
}

struct ProbeService(Arc<Probe>);

#[async_trait]
impl PillarService for ProbeService {
    type Command = agent::Command;
    type Topic = agent::Topic;

    async fn handle(
        &self,
        command: agent::Command,
        _ctx: &RequestContext,
    ) -> Result<agent::Response, RemoteError> {
        if let agent::Command::Configure(_) = command {
            let _held = Arc::clone(&self.0.held);
            std::future::pending::<()>().await;
        }
        Ok(agent::Response::Ack)
    }

    async fn subscribe(
        &self,
        _topic: agent::Topic,
        _ctx: &RequestContext,
    ) -> Result<mpsc::Receiver<agent::Event>, RemoteError> {
        let (tx, rx) = mpsc::channel(16);
        let probe = Arc::clone(&self.0);
        tokio::spawn(async move {
            for _ in 0..PUSHED_EVENTS {
                if tx.send(agent::Event::Status(status())).await.is_err() {
                    break;
                }
            }
            tx.closed().await;
            probe.streams_ended.fetch_add(1, Ordering::SeqCst);
        });
        Ok(rx)
    }
}

/// The agent's end of an in-memory connection.
struct TestConn(DuplexStream);

impl AsyncRead for TestConn {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for TestConn {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl ServerConnection for TestConn {
    fn peer_credentials(&self) -> std::io::Result<PeerCredentials> {
        Ok(PeerCredentials::Windows(WindowsPeer {
            pid: 1,
            user_sid: "S-1-5-21-1".into(),
            is_local_system: false,
            is_elevated_admin: false,
            is_interactive: true,
        }))
    }
}

struct Harness {
    probe: Arc<Probe>,
    dispatcher: Arc<Dispatcher>,
    config: Arc<SessionConfig>,
}

impl Harness {
    fn new() -> Self {
        let probe = Arc::new(Probe::default());
        let mut dispatcher = Dispatcher::new(Arc::new(AllowAll));
        dispatcher
            .register(ProbeService(Arc::clone(&probe)))
            .unwrap();
        Self {
            probe,
            dispatcher: Arc::new(dispatcher),
            config: Arc::new(SessionConfig {
                write_timeout: WRITE_TIMEOUT,
                ..SessionConfig::default()
            }),
        }
    }

    /// Starts a session and completes the client handshake on it.
    async fn connect(&self) -> TestClient {
        let (mut client, server) = tokio::io::duplex(PIPE_BUFFER);
        let session = tokio::spawn(serve_connection(
            TestConn(server),
            Arc::clone(&self.dispatcher),
            Arc::clone(&self.config),
        ));
        let negotiated = client_handshake(&mut client, &ClientHello::new("session-test"))
            .await
            .unwrap();
        TestClient {
            stream: client,
            version: negotiated.version,
            codec: FrameCodec::new(DEFAULT_MAX_FRAME_LEN),
            session,
            next_id: 1,
        }
    }
}

struct TestClient {
    stream: DuplexStream,
    version: u16,
    codec: FrameCodec,
    session: JoinHandle<()>,
    next_id: u64,
}

impl TestClient {
    async fn send(&mut self, message: Message) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let envelope = Envelope::with_version(self.version, id, message);
        self.codec
            .write_message(&mut self.stream, &envelope)
            .await
            .unwrap();
        id
    }

    async fn subscribe_status(&mut self) -> u64 {
        let subscribe = Subscribe::from_topic(&agent::Topic::Status { interval_ms: 1 }).unwrap();
        self.send(Message::Subscribe(subscribe)).await
    }

    async fn request(&mut self, command: &agent::Command) -> u64 {
        self.send(Message::Request(Request::from_command(command).unwrap()))
            .await
    }

    async fn next(&mut self) -> Envelope {
        tokio::time::timeout(SLACK, self.codec.read_message(&mut self.stream))
            .await
            .expect("agent pushed within the slack")
            .unwrap()
            .expect("session still open")
    }

    /// Reads until the response to `id`, counting the event pushes seen.
    async fn response_to(&mut self, id: u64) -> (Response, usize) {
        let mut events = 0;
        loop {
            let envelope = self.next().await;
            match envelope.message {
                Message::Response(response) if envelope.id == id => return (response, events),
                Message::Event(_) => events += 1,
                other => panic!("unexpected message {other:?}"),
            }
        }
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SLACK;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn read_status() -> agent::Command {
    agent::Command::Read(agent::ReadCommand::Status)
}

fn held_configure() -> agent::Command {
    agent::Command::Configure(agent::ConfigureCommand::SetLogLevel {
        level: agent::LogLevel::Info,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_stops_reading_is_closed_and_its_tasks_end() {
    let harness = Harness::new();
    let mut wedged = harness.connect().await;
    let mut healthy = harness.connect().await;

    let started = Instant::now();
    wedged.subscribe_status().await;
    wedged.request(&held_configure()).await;
    wait_until("the held request is in flight", || {
        Arc::strong_count(&harness.probe.held) == 2
    })
    .await;

    let subscribed = healthy.subscribe_status().await;
    let (response, _) = healthy.response_to(subscribed).await;
    assert!(matches!(response, Response::Subscribed { .. }));
    let mut events = 0;
    while events < PUSHED_EVENTS {
        if let Message::Event(_) = healthy.next().await.message {
            events += 1;
        }
    }

    tokio::time::timeout(WRITE_TIMEOUT + SLACK, &mut wedged.session)
        .await
        .expect("the wedged session closes within the write timeout")
        .unwrap();
    let open_for = started.elapsed();
    assert!(open_for >= WRITE_TIMEOUT && open_for <= WRITE_TIMEOUT + SLACK);
    // The agent end is gone: reading stops after the buffered bytes, which
    // may end in a partly written frame.
    let drained = tokio::time::timeout(SLACK, async {
        let mut frames = 0usize;
        while let Ok(Some(_)) = wedged
            .codec
            .read_message::<Envelope, _>(&mut wedged.stream)
            .await
        {
            frames += 1;
        }
        frames
    })
    .await
    .expect("the agent end of the wedged connection is closed");
    assert!(drained < PUSHED_EVENTS);

    wait_until("the wedged stream is dropped", || {
        harness.probe.streams_ended.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(
        Arc::strong_count(&harness.probe.held),
        1,
        "the held request task ended with the session"
    );

    let id = healthy.request(&read_status()).await;
    let (response, _) = healthy.response_to(id).await;
    assert!(matches!(response, Response::Ok { .. }));
    assert!(!healthy.session.is_finished());
    assert_eq!(harness.probe.streams_ended.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_client_stays_connected_past_the_write_timeout() {
    let harness = Harness::new();
    let mut idle = harness.connect().await;

    tokio::time::sleep(WRITE_TIMEOUT * 3).await;
    assert!(!idle.session.is_finished());

    let id = idle.request(&read_status()).await;
    let (response, _) = idle.response_to(id).await;
    assert!(matches!(response, Response::Ok { .. }));
    assert!(!idle.session.is_finished());
}
