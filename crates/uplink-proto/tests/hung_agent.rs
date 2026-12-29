//! The client against an agent that stops answering: how long a request
//! waits, when the connection is given up, and that no stream is left open on
//! the agent once nobody listens.
#![allow(clippy::unwrap_used)]

use std::io;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::sync::mpsc;
use tokio::time::Instant;
use uplink_proto::agent;
use uplink_proto::client::{
    Backoff, ClientError, Connection, ConnectionConfig, ReconnectingClient,
};
use uplink_proto::codec::FrameCodec;
use uplink_proto::envelope::{Envelope, EventPush, Message, Response, SubscriptionId};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::handshake::{
    read_client_hello, write_server_hello, ServerHello, PROTOCOL_VERSION,
};
use uplink_proto::transport::{Endpoint, Listener, PeerCredentials, ServerConnection, Transport};

const PIPE: usize = 64 * 1024;

/// The agent's end of a connection, driven by the test.
struct FakeAgent(DuplexStream);

impl FakeAgent {
    async fn accept(mut stream: DuplexStream) -> Self {
        read_client_hello(&mut stream).await.unwrap();
        let hello = ServerHello::Accepted {
            version: PROTOCOL_VERSION,
            agent_version: "0.0.0-test".into(),
        };
        write_server_hello(&mut stream, &hello).await.unwrap();
        Self(stream)
    }

    async fn next(&mut self) -> Option<Envelope> {
        FrameCodec::default()
            .read_message(&mut self.0)
            .await
            .ok()
            .flatten()
    }

    async fn send(&mut self, id: u64, message: Message) {
        let envelope = Envelope::with_version(PROTOCOL_VERSION, id, message);
        let _ = FrameCodec::default()
            .write_message(&mut self.0, &envelope)
            .await;
    }

    async fn reply(&mut self, id: u64, response: Response) {
        self.send(id, Message::Response(response)).await;
    }
}

fn ack() -> Response {
    Response::Ok {
        body: FrameCodec::encode(&agent::Response::Ack).unwrap(),
    }
}

async fn connect(config: &ConnectionConfig) -> (Connection, FakeAgent) {
    let (client, server) = tokio::io::duplex(PIPE);
    let (connection, agent) = tokio::join!(
        Connection::establish(client, config),
        FakeAgent::accept(server)
    );
    (connection.unwrap(), agent)
}

fn read() -> agent::Command {
    agent::Command::Read(agent::ReadCommand::Status)
}

fn change() -> agent::Command {
    agent::Command::Configure(agent::ConfigureCommand::SetLogLevel {
        level: agent::LogLevel::Debug,
    })
}

const TOPIC: agent::Topic = agent::Topic::Status { interval_ms: 1000 };

async fn waited(connection: &Connection, command: &agent::Command) -> (Duration, ClientError) {
    let started = Instant::now();
    let error = connection.request(command).await.unwrap_err();
    (started.elapsed(), error)
}

#[tokio::test(start_paused = true)]
async fn a_read_gives_up_much_sooner_than_a_change() {
    let (connection, _agent) = connect(&ConnectionConfig::default()).await;
    let (read_wait, _) = waited(&connection, &read()).await;
    let (change_wait, _) = waited(&connection, &change()).await;
    assert!(read_wait <= Duration::from_secs(60), "{read_wait:?}");
    // An approval prompt stays open for two minutes and the change runs after it.
    assert!(change_wait >= Duration::from_secs(180), "{change_wait:?}");
}

#[tokio::test(start_paused = true)]
async fn a_change_without_an_answer_has_an_unknown_result() {
    let (connection, _agent) = connect(&ConnectionConfig::default()).await;
    let (_, error) = waited(&connection, &change()).await;
    assert!(error.to_string().contains("unknown"), "{error}");

    let (connection, mut agent) = connect(&ConnectionConfig::default()).await;
    let command = change();
    let (error, ()) = tokio::join!(connection.request(&command), async move {
        agent.next().await.unwrap();
    });
    let error = error.unwrap_err();
    assert!(error.to_string().contains("unknown"), "{error}");
}

/// Answers a subscribe after the caller left; the next message has to close it.
async fn late_subscribe_is_closed(agent: &mut FakeAgent, id: u64) {
    let subscription = SubscriptionId(41);
    agent.reply(id, Response::Subscribed { subscription }).await;
    let next = tokio::time::timeout(Duration::from_secs(5), agent.next())
        .await
        .expect("the client closes the stream nobody waits for")
        .unwrap();
    match next.message {
        Message::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.subscription, subscription),
        other => panic!("expected an unsubscribe, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_subscribe_answered_after_its_timeout_is_closed_on_the_agent() {
    let (connection, mut agent) = connect(&ConnectionConfig::default()).await;
    let error = connection.subscribe(&TOPIC).await.err().unwrap();
    assert!(matches!(error, ClientError::Timeout), "{error:?}");
    let request = agent.next().await.unwrap();
    late_subscribe_is_closed(&mut agent, request.id).await;
}

#[tokio::test(start_paused = true)]
async fn a_subscribe_whose_caller_left_is_closed_on_the_agent() {
    let (connection, mut agent) = connect(&ConnectionConfig::default()).await;
    let caller = tokio::spawn({
        let connection = connection.clone();
        async move { connection.subscribe(&TOPIC).await.map(|_| ()) }
    });
    let request = agent.next().await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    late_subscribe_is_closed(&mut agent, request.id).await;
}

/// A new subscription to the same topic keeps its stream while the abandoned
/// one is closed.
#[tokio::test(start_paused = true)]
async fn closing_an_abandoned_stream_leaves_a_newer_one_open() {
    let (connection, mut agent) = connect(&ConnectionConfig::default()).await;
    let caller = tokio::spawn({
        let connection = connection.clone();
        async move { connection.subscribe(&TOPIC).await.map(|_| ()) }
    });
    let abandoned = agent.next().await.unwrap();
    caller.abort();
    let _ = caller.await;

    let kept = SubscriptionId(42);
    let (subscription, ()) = tokio::join!(connection.subscribe(&TOPIC), async {
        let request = agent.next().await.unwrap();
        agent
            .reply(request.id, Response::Subscribed { subscription: kept })
            .await;
    });
    let mut subscription = subscription.unwrap();
    late_subscribe_is_closed(&mut agent, abandoned.id).await;

    let body = FrameCodec::encode(&agent::Event::Status(status())).unwrap();
    let push = EventPush {
        subscription: kept,
        body,
    };
    agent.send(0, Message::Event(push)).await;
    assert!(subscription.next().await.unwrap().is_ok());
}

fn status() -> agent::AgentStatus {
    agent::AgentStatus {
        agent_version: "0.0.0-test".into(),
        protocol_version: PROTOCOL_VERSION,
        uptime_secs: 1,
        privilege_mode: uplink_core::collector::PrivilegeMode::Degraded,
        paused: false,
        collectors: vec![],
    }
}

/// Hands the agent's end of every connection the client opens to the test.
#[derive(Clone)]
struct FakeTransport(mpsc::UnboundedSender<DuplexStream>);

struct NoListener;

struct NoConnection(DuplexStream);

impl AsyncRead for NoConnection {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for NoConnection {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl ServerConnection for NoConnection {
    fn peer_credentials(&self) -> io::Result<PeerCredentials> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[async_trait]
impl Listener for NoListener {
    type Connection = NoConnection;

    async fn accept(&mut self) -> io::Result<Self::Connection> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[async_trait]
impl Transport for FakeTransport {
    type Listener = NoListener;
    type ClientStream = DuplexStream;

    fn bind(&self, _endpoint: &Endpoint) -> io::Result<Self::Listener> {
        Ok(NoListener)
    }

    async fn connect(&self, _endpoint: &Endpoint) -> io::Result<DuplexStream> {
        let (client, server) = tokio::io::duplex(PIPE);
        self.0
            .send(server)
            .map_err(|_| io::Error::from(io::ErrorKind::ConnectionRefused))?;
        Ok(client)
    }
}

struct Harness {
    client: ReconnectingClient,
    connects: mpsc::UnboundedReceiver<DuplexStream>,
}

impl Harness {
    fn new() -> Self {
        let (tx, connects) = mpsc::unbounded_channel();
        let client = ReconnectingClient::spawn(
            FakeTransport(tx),
            Endpoint::new("fake"),
            ConnectionConfig::default(),
            Backoff::default(),
        );
        Self { client, connects }
    }

    async fn accept(&mut self) -> FakeAgent {
        let agent = FakeAgent::accept(self.connects.recv().await.unwrap()).await;
        self.client
            .wait_connected(Duration::from_secs(5))
            .await
            .unwrap();
        agent
    }

    /// How long the current connection lasts, up to `limit`.
    async fn lasts(&self, limit: Duration) -> Option<Duration> {
        let started = Instant::now();
        self.client.wait_disconnected(limit).await.ok()?;
        Some(started.elapsed())
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_stops_answering_is_disconnected_and_connected_again() {
    let mut harness = Harness::new();
    let _hung = harness.accept().await;
    let lasted = harness.lasts(Duration::from_secs(120)).await;
    assert!(lasted.is_some(), "still shown as connected after 2 minutes");
    harness.accept().await;
    assert!(harness.client.status().is_connected());
}

/// Any answer proves the agent is alive, so an agent that refuses the request
/// stays connected.
#[tokio::test(start_paused = true)]
async fn an_agent_that_refuses_the_liveness_request_stays_connected() {
    let mut harness = Harness::new();
    let mut agent = harness.accept().await;
    let answering = tokio::spawn(async move {
        while let Some(request) = agent.next().await {
            let error = RemoteError::new(ErrorCode::BadRequest, "Not understood.");
            agent.reply(request.id, Response::Error(error)).await;
        }
    });
    assert_eq!(harness.lasts(Duration::from_secs(3600)).await, None);
    answering.abort();
}

/// A change waiting for approval is not answered for minutes, but everything
/// else still is.
#[tokio::test(start_paused = true)]
async fn an_agent_busy_with_one_long_change_stays_connected() {
    let mut harness = Harness::new();
    let mut agent = harness.accept().await;
    let connection = harness.client.connection().unwrap();
    let answering = tokio::spawn(async move {
        let mut held = None;
        let started = Instant::now();
        loop {
            let until = started + Duration::from_secs(170);
            match tokio::time::timeout_at(until, agent.next()).await {
                Ok(Some(request)) => match &request.message {
                    Message::Request(body)
                        if body.tier == uplink_core::tier::PermissionTier::Configure =>
                    {
                        held = Some(request.id);
                    }
                    _ => agent.reply(request.id, ack()).await,
                },
                Ok(None) => return,
                Err(_) => {
                    agent.reply(held.take().unwrap(), ack()).await;
                    std::future::pending::<()>().await;
                }
            }
        }
    });
    assert!(connection.request(&change()).await.is_ok());
    answering.abort();
}

/// Requests the agent cannot get to yet do not make it look hung: it reads
/// nothing new while it handles its limit of requests.
#[tokio::test(start_paused = true)]
async fn an_agent_at_its_request_limit_stays_connected() {
    let mut harness = Harness::new();
    let mut agent = harness.accept().await;
    let connection = harness.client.connection().unwrap();
    let changes: Vec<_> = (0..32)
        .map(|_| {
            let connection = connection.clone();
            tokio::spawn(async move { connection.request(&change()).await })
        })
        .collect();
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(agent.next().await.unwrap().id);
    }
    assert_eq!(harness.lasts(Duration::from_secs(170)).await, None);
    for id in held {
        agent.reply(id, ack()).await;
    }
    for change in changes {
        assert!(change.await.unwrap().is_ok());
    }
}

/// A stream that is read slowly holds back every answer behind it.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_of_a_busy_stream_stays_connected() {
    let mut harness = Harness::new();
    let mut agent = harness.accept().await;
    let connection = harness.client.connection().unwrap();
    let subscription = SubscriptionId(1);
    let (stream, ()) = tokio::join!(connection.subscribe(&TOPIC), async {
        let request = agent.next().await.unwrap();
        agent
            .reply(request.id, Response::Subscribed { subscription })
            .await;
    });
    let _unread = stream.unwrap();
    let body = FrameCodec::encode(&agent::Event::Status(status())).unwrap();
    let pushing = tokio::spawn(async move {
        loop {
            let body = body.clone();
            agent
                .send(0, Message::Event(EventPush { subscription, body }))
                .await;
        }
    });
    assert_eq!(harness.lasts(Duration::from_secs(600)).await, None);
    pushing.abort();
}

/// While the computer sleeps the clock jumps far ahead in one step.
#[tokio::test]
async fn waking_up_from_sleep_neither_disconnects_nor_expires_a_request() {
    tokio::time::pause();
    let mut harness = Harness::new();
    let mut agent = harness.accept().await;
    let connection = harness.client.connection().unwrap();
    let request = tokio::spawn({
        let connection = connection.clone();
        async move { connection.request(&read()).await }
    });
    let asked = agent.next().await.unwrap();
    // Silent for long enough that a sign of life is due.
    tokio::time::sleep(Duration::from_secs(20)).await;
    tokio::time::advance(Duration::from_secs(8 * 3600)).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    agent.reply(asked.id, ack()).await;
    assert!(request.await.unwrap().is_ok());
    assert!(harness.client.status().is_connected());
}

/// The commands that wait for hardware or collect a report are reads.
#[test]
fn slow_reads_get_the_long_limit() {
    use uplink_proto::pillar::{PillarCommand, ReplyLimit};
    use uplink_proto::{reachability, resources};
    let probe = resources::Command::Read(resources::ReadCommand::ProbeCpuSensor);
    assert_eq!(probe.reply_limit(), ReplyLimit::Long);
    let report = reachability::Command::Read(reachability::ReadCommand::IncidentReport {
        target_id: "a".into(),
        kind: reachability::ReachabilityEventKind::EndpointDown,
        ts_unix_ms: 1,
        format: reachability::ReportFormat::Html,
        theme: None,
    });
    assert_eq!(report.reply_limit(), ReplyLimit::Long);
    assert_eq!(read().reply_limit(), ReplyLimit::Short);
    assert_eq!(change().reply_limit(), ReplyLimit::Long);
}
