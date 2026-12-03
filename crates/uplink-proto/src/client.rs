//! Client side of the protocol, shared by the `uplink-ui` app and tests:
//!
//! - [`Connection`]: one handshaken connection with typed request/response and
//!   subscriptions, multiplexed by correlation id.
//! - [`ReconnectingClient`]: keeps a [`Connection`] alive across agent
//!   restarts with capped exponential [`Backoff`] and publishes a
//!   [`ConnectionStatus`] for degraded-mode detection.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::codec::{FrameCodec, FrameError};
use crate::envelope::{
    Envelope, Message, Request, Response, Subscribe, SubscriptionId, Unsubscribe,
};
use crate::error::RemoteError;
use crate::handshake::{client_handshake, ClientHello, HandshakeError};
use crate::pillar::{PillarCommand, PillarTopic};
use crate::transport::{Endpoint, Transport};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("transport error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error(transparent)]
    Handshake(#[from] HandshakeError),
    #[error("agent refused the request: {0}")]
    Remote(RemoteError),
    #[error("connection to the agent closed")]
    Disconnected,
    #[error("not connected to the agent")]
    NotConnected,
    #[error("timed out waiting for the agent")]
    Timeout,
    #[error("protocol violation: {0}")]
    Protocol(String),
}

impl ClientError {
    /// The remote error, if the agent explicitly refused the request.
    pub fn remote(&self) -> Option<&RemoteError> {
        match self {
            ClientError::Remote(err) => Some(err),
            _ => None,
        }
    }

    /// True when the operating system refused the connection (EACCES on a
    /// Unix socket, access denied on a named pipe): the agent is running but
    /// this account may not use it. A refusal raised by the client's own
    /// server-trust check has no OS error code and does not count.
    pub fn is_access_denied(&self) -> bool {
        matches!(
            self,
            ClientError::Io(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    && err.raw_os_error().is_some()
        )
    }
}

#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    /// Label sent in the hello (logged by the agent, not trusted).
    pub client_name: String,
    pub handshake_timeout: Duration,
    /// Upper bound for one request/response round trip. Generous because
    /// `Configure` requests may wait on an interactive polkit prompt.
    pub request_timeout: Duration,
    pub max_frame_len: u32,
    /// Buffered events per subscription before back-pressure applies.
    pub subscription_buffer: usize,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            client_name: "uplink-client".to_string(),
            handshake_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(150),
            max_frame_len: crate::codec::DEFAULT_MAX_FRAME_LEN,
            subscription_buffer: 256,
        }
    }
}

enum Pending {
    Request(oneshot::Sender<Response>),
    Subscribe {
        reply: oneshot::Sender<Response>,
        events: mpsc::Sender<Vec<u8>>,
    },
}

struct Shared {
    version: u16,
    agent_version: String,
    request_timeout: Duration,
    subscription_buffer: usize,
    next_id: AtomicU64,
    outgoing: mpsc::Sender<Envelope>,
    pending: Mutex<HashMap<u64, Pending>>,
    subscriptions: Mutex<HashMap<SubscriptionId, mpsc::Sender<Vec<u8>>>>,
    closed_tx: watch::Sender<bool>,
}

impl Shared {
    fn mark_closed(&self) {
        self.closed_tx.send_replace(true);
        self.pending.lock().expect("pending lock").clear();
        self.subscriptions
            .lock()
            .expect("subscriptions lock")
            .clear();
    }

    fn is_closed(&self) -> bool {
        *self.closed_tx.borrow()
    }
}

struct TaskGuard(Vec<JoinHandle<()>>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// A handshaken connection to the agent. Cheap to clone; the background I/O
/// tasks stop when the last clone is dropped.
#[derive(Clone)]
pub struct Connection {
    shared: Arc<Shared>,
    _tasks: Arc<TaskGuard>,
}

impl Connection {
    /// Performs the handshake on `stream` and starts the I/O tasks.
    pub async fn establish<S>(mut stream: S, config: &ConnectionConfig) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let hello = ClientHello::new(config.client_name.clone());
        let negotiated = tokio::time::timeout(
            config.handshake_timeout,
            client_handshake(&mut stream, &hello),
        )
        .await
        .map_err(|_| ClientError::Timeout)??;

        let (mut reader, mut writer) = tokio::io::split(stream);
        let (outgoing, mut outgoing_rx) = mpsc::channel::<Envelope>(256);
        let (closed_tx, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            version: negotiated.version,
            agent_version: negotiated.agent_version,
            request_timeout: config.request_timeout,
            subscription_buffer: config.subscription_buffer.max(1),
            next_id: AtomicU64::new(1),
            outgoing,
            pending: Mutex::new(HashMap::new()),
            subscriptions: Mutex::new(HashMap::new()),
            closed_tx,
        });
        let codec = FrameCodec::new(config.max_frame_len);

        let writer_shared = Arc::clone(&shared);
        let writer_task = tokio::spawn(async move {
            while let Some(envelope) = outgoing_rx.recv().await {
                let written = async {
                    let payload = FrameCodec::encode(&envelope)?;
                    codec.write_frame(&mut writer, &payload).await
                }
                .await;
                if let Err(err) = written {
                    tracing::debug!(%err, "ipc client write failed");
                    break;
                }
            }
            writer_shared.mark_closed();
        });

        let reader_shared = Arc::clone(&shared);
        let reader_task = tokio::spawn(async move {
            loop {
                let envelope: Envelope = match codec.read_message(&mut reader).await {
                    Ok(Some(envelope)) => envelope,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::debug!(%err, "ipc client read failed");
                        break;
                    }
                };
                if envelope.version != reader_shared.version {
                    tracing::warn!(
                        got = envelope.version,
                        negotiated = reader_shared.version,
                        "agent sent an envelope with the wrong protocol version; closing"
                    );
                    break;
                }
                match envelope.message {
                    Message::Response(response) => {
                        let pending = reader_shared
                            .pending
                            .lock()
                            .expect("pending lock")
                            .remove(&envelope.id);
                        match pending {
                            Some(Pending::Request(reply)) => {
                                let _ = reply.send(response);
                            }
                            Some(Pending::Subscribe { reply, events }) => {
                                // Register before handing back the reply so no
                                // event that follows can be missed.
                                if let Response::Subscribed { subscription } = &response {
                                    reader_shared
                                        .subscriptions
                                        .lock()
                                        .expect("subscriptions lock")
                                        .insert(*subscription, events);
                                }
                                let _ = reply.send(response);
                            }
                            None => {
                                tracing::debug!(id = envelope.id, "response for unknown request")
                            }
                        }
                    }
                    Message::Event(push) => {
                        let sender = reader_shared
                            .subscriptions
                            .lock()
                            .expect("subscriptions lock")
                            .get(&push.subscription)
                            .cloned();
                        if let Some(sender) = sender {
                            if sender.send(push.body).await.is_err() {
                                reader_shared
                                    .subscriptions
                                    .lock()
                                    .expect("subscriptions lock")
                                    .remove(&push.subscription);
                            }
                        }
                    }
                    other => {
                        tracing::warn!(
                            ?other,
                            "agent sent a client-to-agent message kind; closing"
                        );
                        break;
                    }
                }
            }
            reader_shared.mark_closed();
        });

        Ok(Self {
            shared,
            _tasks: Arc::new(TaskGuard(vec![reader_task, writer_task])),
        })
    }

    pub fn protocol_version(&self) -> u16 {
        self.shared.version
    }

    pub fn agent_version(&self) -> &str {
        &self.shared.agent_version
    }

    pub fn is_closed(&self) -> bool {
        self.shared.is_closed()
    }

    /// Resolves once the connection has closed.
    pub async fn closed(&self) {
        let mut rx = self.shared.closed_tx.subscribe();
        let _ = rx.wait_for(|closed| *closed).await;
    }

    /// Sends a typed pillar command and decodes its typed response.
    pub async fn request<C: PillarCommand>(&self, command: &C) -> Result<C::Response, ClientError> {
        let body = self.request_raw(Request::from_command(command)?).await?;
        Ok(FrameCodec::decode(&body)?)
    }

    /// Sends a pre-built request (tier, pillar and body chosen by the
    /// caller) and returns the raw response body.
    pub async fn request_raw(&self, request: Request) -> Result<Vec<u8>, ClientError> {
        match self.round_trip(Message::Request(request), None).await? {
            Response::Ok { body } => Ok(body),
            Response::Error(err) => Err(ClientError::Remote(err)),
            other => Err(ClientError::Protocol(format!(
                "unexpected reply to request: {other:?}"
            ))),
        }
    }

    /// Opens a typed server-push subscription.
    pub async fn subscribe<T: PillarTopic>(
        &self,
        topic: &T,
    ) -> Result<Subscription<T::Event>, ClientError> {
        self.subscribe_raw(Subscribe::from_topic(topic)?).await
    }

    /// Opens a subscription from a pre-built [`Subscribe`] (tier, pillar and
    /// topic chosen by the caller), decoding events as `E`.
    pub async fn subscribe_raw<E>(
        &self,
        subscribe: Subscribe,
    ) -> Result<Subscription<E>, ClientError>
    where
        E: serde::de::DeserializeOwned,
    {
        let (events_tx, events_rx) = mpsc::channel(self.shared.subscription_buffer);
        match self
            .round_trip(Message::Subscribe(subscribe), Some(events_tx))
            .await?
        {
            Response::Subscribed { subscription } => Ok(Subscription {
                id: subscription,
                events: events_rx,
                connection: self.clone(),
                active: true,
                _event: PhantomData,
            }),
            Response::Error(err) => Err(ClientError::Remote(err)),
            other => Err(ClientError::Protocol(format!(
                "unexpected reply to subscribe: {other:?}"
            ))),
        }
    }

    fn next_id(&self) -> u64 {
        self.shared.next_id.fetch_add(1, Ordering::Relaxed)
    }

    async fn round_trip(
        &self,
        message: Message,
        events: Option<mpsc::Sender<Vec<u8>>>,
    ) -> Result<Response, ClientError> {
        let id = self.next_id();
        let (reply_tx, reply_rx) = oneshot::channel();
        let pending = match events {
            Some(events) => Pending::Subscribe {
                reply: reply_tx,
                events,
            },
            None => Pending::Request(reply_tx),
        };
        self.shared
            .pending
            .lock()
            .expect("pending lock")
            .insert(id, pending);
        // Checked after inserting: `mark_closed` sets the flag before clearing
        // the map, so either we see the flag or our entry gets cleared.
        if self.shared.is_closed() {
            self.shared
                .pending
                .lock()
                .expect("pending lock")
                .remove(&id);
            return Err(ClientError::Disconnected);
        }
        let envelope = Envelope::with_version(self.shared.version, id, message);
        if self.shared.outgoing.send(envelope).await.is_err() {
            self.shared
                .pending
                .lock()
                .expect("pending lock")
                .remove(&id);
            return Err(ClientError::Disconnected);
        }
        match tokio::time::timeout(self.shared.request_timeout, reply_rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err(ClientError::Disconnected),
            Err(_) => {
                self.shared
                    .pending
                    .lock()
                    .expect("pending lock")
                    .remove(&id);
                Err(ClientError::Timeout)
            }
        }
    }
}

/// A server-push stream. Dropping it unsubscribes (best effort).
pub struct Subscription<E> {
    id: SubscriptionId,
    events: mpsc::Receiver<Vec<u8>>,
    connection: Connection,
    active: bool,
    _event: PhantomData<fn() -> E>,
}

impl<E: serde::de::DeserializeOwned> Subscription<E> {
    pub fn id(&self) -> SubscriptionId {
        self.id
    }

    /// Next event; `None` once the subscription or connection has ended.
    pub async fn next(&mut self) -> Option<Result<E, ClientError>> {
        let bytes = self.events.recv().await?;
        Some(FrameCodec::decode(&bytes).map_err(ClientError::from))
    }

    /// Explicitly closes the stream and waits for the agent to confirm.
    pub async fn unsubscribe(mut self) -> Result<(), ClientError> {
        self.active = false;
        self.connection
            .shared
            .subscriptions
            .lock()
            .expect("subscriptions lock")
            .remove(&self.id);
        let message = Message::Unsubscribe(Unsubscribe {
            subscription: self.id,
        });
        match self.connection.round_trip(message, None).await? {
            Response::Unsubscribed => Ok(()),
            Response::Error(err) => Err(ClientError::Remote(err)),
            other => Err(ClientError::Protocol(format!(
                "unexpected reply to unsubscribe: {other:?}"
            ))),
        }
    }
}

impl<E> Drop for Subscription<E> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let shared = &self.connection.shared;
        shared
            .subscriptions
            .lock()
            .expect("subscriptions lock")
            .remove(&self.id);
        if !shared.is_closed() {
            let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
            let _ = shared.outgoing.try_send(Envelope::with_version(
                shared.version,
                id,
                Message::Unsubscribe(Unsubscribe {
                    subscription: self.id,
                }),
            ));
        }
    }
}

/// Capped exponential backoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(Duration::from_millis(100), Duration::from_secs(5))
    }
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        let initial = initial.max(Duration::from_millis(1)).min(max);
        Self {
            initial,
            max,
            next: initial,
        }
    }

    /// Returns the delay to wait now and doubles the following one (capped).
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(self.max);
        delay
    }

    pub fn reset(&mut self) {
        self.next = self.initial;
    }

    pub fn max(&self) -> Duration {
        self.max
    }
}

/// Connection state published by [`ReconnectingClient`], serialised for the
/// UI as `{ "state": "connected", ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ConnectionStatus {
    /// Attempting to connect (`attempt` starts at 1).
    Connecting { attempt: u32 },
    #[serde(rename_all = "camelCase")]
    Connected {
        protocol_version: u16,
        agent_version: String,
    },
    /// Not connected - the UI should run in degraded mode. A retry happens
    /// after `retry_in_ms`.
    #[serde(rename_all = "camelCase")]
    Disconnected {
        last_error: Option<String>,
        /// The last attempt was refused by the operating system's access
        /// check, so the agent is running but this account cannot reach it.
        #[serde(default)]
        access_denied: bool,
        retry_in_ms: u64,
    },
}

impl ConnectionStatus {
    pub fn is_connected(&self) -> bool {
        matches!(self, ConnectionStatus::Connected { .. })
    }
}

/// Keeps a [`Connection`] to the agent alive in a background task.
pub struct ReconnectingClient {
    status: watch::Receiver<ConnectionStatus>,
    connection: watch::Receiver<Option<Connection>>,
    task: JoinHandle<()>,
}

impl ReconnectingClient {
    /// Starts connecting immediately. Must be called inside a tokio runtime.
    /// Never fails: an absent agent is reported via [`ConnectionStatus`].
    pub fn spawn<T: Transport>(
        transport: T,
        endpoint: Endpoint,
        config: ConnectionConfig,
        backoff: Backoff,
    ) -> Self {
        let (status_tx, status) = watch::channel(ConnectionStatus::Connecting { attempt: 1 });
        let (connection_tx, connection) = watch::channel(None);
        let task = tokio::spawn(Self::run(
            transport,
            endpoint,
            config,
            backoff,
            status_tx,
            connection_tx,
        ));
        Self {
            status,
            connection,
            task,
        }
    }

    async fn run<T: Transport>(
        transport: T,
        endpoint: Endpoint,
        config: ConnectionConfig,
        mut backoff: Backoff,
        status_tx: watch::Sender<ConnectionStatus>,
        connection_tx: watch::Sender<Option<Connection>>,
    ) {
        let mut attempt: u32 = 0;
        loop {
            attempt = attempt.saturating_add(1);
            status_tx.send_replace(ConnectionStatus::Connecting { attempt });
            let result = async {
                let stream =
                    tokio::time::timeout(config.handshake_timeout, transport.connect(&endpoint))
                        .await
                        .map_err(|_| ClientError::Timeout)??;
                Connection::establish(stream, &config).await
            }
            .await;

            let mut access_denied = false;
            let last_error = match result {
                Ok(connection) => {
                    attempt = 0;
                    backoff.reset();
                    tracing::info!(%endpoint, version = connection.protocol_version(), "connected to agent");
                    status_tx.send_replace(ConnectionStatus::Connected {
                        protocol_version: connection.protocol_version(),
                        agent_version: connection.agent_version().to_string(),
                    });
                    connection_tx.send_replace(Some(connection.clone()));
                    connection.closed().await;
                    tracing::warn!(%endpoint, "agent connection closed");
                    Some("connection closed".to_string())
                }
                Err(err) => {
                    tracing::debug!(%endpoint, %err, "agent connection attempt failed");
                    access_denied = err.is_access_denied();
                    Some(err.to_string())
                }
            };

            let delay = backoff.next_delay();
            // Publish `Disconnected` before clearing the connection:
            // `wait_disconnected()` only unblocks once `connection_tx` changes,
            // so publishing status first means nobody woken by that can ever
            // observe a stale `Connected` status right after.
            status_tx.send_replace(ConnectionStatus::Disconnected {
                last_error,
                access_denied,
                retry_in_ms: delay.as_millis() as u64,
            });
            connection_tx.send_replace(None);
            tokio::time::sleep(delay).await;
        }
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status.borrow().clone()
    }

    /// Change-notifying view of the status (for forwarding to the UI).
    pub fn watch_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.status.clone()
    }

    /// The live connection, if any.
    pub fn connection(&self) -> Result<Connection, ClientError> {
        self.connection
            .borrow()
            .clone()
            .filter(|c| !c.is_closed())
            .ok_or(ClientError::NotConnected)
    }

    /// Waits until a live connection exists or `timeout` elapses.
    pub async fn wait_connected(&self, timeout: Duration) -> Result<Connection, ClientError> {
        let mut rx = self.connection.clone();
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(connection) = rx.borrow_and_update().clone().filter(|c| !c.is_closed())
                {
                    return Ok(connection);
                }
                if rx.changed().await.is_err() {
                    return Err(ClientError::NotConnected);
                }
            }
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    /// Waits until the published connection is gone (disconnect detected).
    ///
    /// Only `run()`'s own `connection_tx.send_replace(None)` satisfies this -
    /// not `Connection::is_closed()` on the still-published connection.
    /// `Shared::mark_closed()` (in the reader/writer I/O tasks) can flip that
    /// flag before `run()`'s own `connection.closed().await` (on the same
    /// signal) gets polled again, which raced this against `status()` still
    /// reporting `Connected` right after: `run()` always publishes
    /// `Disconnected` before clearing `connection_tx` (see `run()`), so
    /// gating on the latter alone guarantees `status()` is already caught up
    /// once this returns.
    pub async fn wait_disconnected(&self, timeout: Duration) -> Result<(), ClientError> {
        let mut rx = self.connection.clone();
        tokio::time::timeout(timeout, async {
            let _ = rx.wait_for(Option::is_none).await;
        })
        .await
        .map_err(|_| ClientError::Timeout)
    }
}

impl Drop for ReconnectingClient {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap_and_resets() {
        let mut backoff = Backoff::new(Duration::from_millis(100), Duration::from_millis(500));
        let delays: Vec<u64> = (0..5)
            .map(|_| backoff.next_delay().as_millis() as u64)
            .collect();
        assert_eq!(delays, vec![100, 200, 400, 500, 500]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(100));
    }

    #[test]
    fn connection_status_serialises_for_the_ui() {
        let json = serde_json_like(&ConnectionStatus::Disconnected {
            last_error: None,
            access_denied: false,
            retry_in_ms: 200,
        });
        assert!(json.contains("disconnected"));
    }

    #[test]
    fn connect_errors_split_no_access_from_not_running() {
        use std::io::{Error, ErrorKind};
        let denied = ClientError::Io(Error::from_raw_os_error(if cfg!(windows) { 5 } else { 13 }));
        assert!(denied.is_access_denied());
        let missing = ClientError::Io(Error::from_raw_os_error(2));
        assert!(!missing.is_access_denied());
        let refused = ClientError::Io(Error::from(ErrorKind::ConnectionRefused));
        assert!(!refused.is_access_denied());
        let not_found = ClientError::Io(Error::from(ErrorKind::NotFound));
        assert!(!not_found.is_access_denied());
        // The client's own server-trust refusal has no OS error code.
        let untrusted = ClientError::Io(Error::new(ErrorKind::PermissionDenied, "untrusted"));
        assert!(!untrusted.is_access_denied());
        assert!(!ClientError::Timeout.is_access_denied());
    }

    fn serde_json_like(status: &ConnectionStatus) -> String {
        // No serde_json dependency in this crate: round-trip through
        // MessagePack and check the tag name is present in the bytes.
        let bytes = FrameCodec::encode(status).unwrap();
        let back: ConnectionStatus = FrameCodec::decode(&bytes).unwrap();
        assert_eq!(&back, status);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}
