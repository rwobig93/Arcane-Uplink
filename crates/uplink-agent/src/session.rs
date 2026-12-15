//! One client connection: handshake, peer identity and admission, then the
//! envelope loop (requests run concurrently, subscriptions push until
//! unsubscribed or disconnected).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use uplink_proto::codec::{FrameCodec, FrameError, DEFAULT_MAX_FRAME_LEN};
use uplink_proto::compat::PeerCompat;
use uplink_proto::envelope::{Envelope, EventPush, Message, Response, SubscriptionId};
use uplink_proto::error::{ErrorCode, RemoteError};
use uplink_proto::handshake::{
    evaluate_client_hello, read_client_hello, write_server_hello, HandshakeError,
    HandshakeRejection, ServerHello, SUPPORTED_PROTOCOL_VERSIONS,
};
use uplink_proto::transport::ServerConnection;

use crate::authz::AuthzDecision;
use crate::dispatch::{Dispatcher, RequestContext};

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub agent_version: String,
    pub supported_versions: Vec<u16>,
    pub handshake_timeout: Duration,
    pub max_frame_len: u32,
    pub max_subscriptions: usize,
    pub max_in_flight_requests: usize,
    /// Longest one envelope write may stay blocked before the session is
    /// closed. It bounds a client that stopped reading; an idle connection
    /// has no pending write and is never closed by it.
    pub write_timeout: Duration,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            supported_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            handshake_timeout: Duration::from_secs(5),
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_subscriptions: 64,
            max_in_flight_requests: 32,
            write_timeout: Duration::from_secs(30),
        }
    }
}

async fn reject<C: ServerConnection>(
    conn: &mut C,
    config: &SessionConfig,
    reason: HandshakeRejection,
) {
    let reply = ServerHello::Rejected {
        reason,
        server_supported: config.supported_versions.clone(),
    };
    let _ = write_server_hello(conn, &reply).await;
}

/// Serves one accepted connection to completion.
pub async fn serve_connection<C: ServerConnection>(
    mut conn: C,
    dispatcher: Arc<Dispatcher>,
    config: Arc<SessionConfig>,
) {
    let hello =
        match tokio::time::timeout(config.handshake_timeout, read_client_hello(&mut conn)).await {
            Err(_) => {
                tracing::debug!("ipc handshake timed out");
                return;
            }
            Ok(Err(HandshakeError::Frame(FrameError::Decode(err)))) => {
                tracing::debug!(%err, "malformed client hello");
                reject(&mut conn, &config, HandshakeRejection::Malformed).await;
                return;
            }
            Ok(Err(err)) => {
                tracing::debug!(%err, "ipc handshake failed");
                return;
            }
            Ok(Ok(hello)) => hello,
        };

    // Identity is resolved only after a frame was read (Windows requirement).
    let peer = match conn.peer_credentials() {
        Ok(peer) => peer,
        Err(err) => {
            tracing::warn!(%err, "could not resolve ipc peer identity; rejecting");
            reject(&mut conn, &config, HandshakeRejection::Unauthorized).await;
            return;
        }
    };
    tracing::info!(%peer, client = ?hello.client_name, "ipc client connecting");

    if let AuthzDecision::Deny { reason } = dispatcher.authorizer().admit(&peer).await {
        tracing::warn!(%peer, %reason, "ipc client not admitted");
        reject(&mut conn, &config, HandshakeRejection::Unauthorized).await;
        return;
    }

    let version = match evaluate_client_hello(&hello, &config.supported_versions) {
        Ok(version) => version,
        Err(reason) => {
            tracing::warn!(%peer, ?reason, offered = ?hello.supported_versions, "ipc handshake rejected");
            reject(&mut conn, &config, reason).await;
            return;
        }
    };
    let accepted = ServerHello::Accepted {
        version,
        agent_version: config.agent_version.clone(),
    };
    if write_server_hello(&mut conn, &accepted).await.is_err() {
        return;
    }

    let ctx = Arc::new(RequestContext {
        peer,
        protocol_version: version,
    });
    run_session(conn, dispatcher, config, ctx).await;
}

fn response_envelope(version: u16, id: u64, response: Response) -> Envelope {
    Envelope::with_version(version, id, Message::Response(response))
}

fn error_envelope(version: u16, id: u64, code: ErrorCode, message: impl Into<String>) -> Envelope {
    response_envelope(
        version,
        id,
        Response::Error(RemoteError::new(code, message)),
    )
}

async fn run_session<C: ServerConnection>(
    conn: C,
    dispatcher: Arc<Dispatcher>,
    config: Arc<SessionConfig>,
    ctx: Arc<RequestContext>,
) {
    let version = ctx.protocol_version;
    let codec = FrameCodec::new(config.max_frame_len);
    let (mut reader, mut writer) = tokio::io::split(conn);
    let (out_tx, mut out_rx) = mpsc::channel::<Envelope>(256);
    // Cancelled when the writer stops for any reason (write error or write
    // timeout), so the session closes even while the client keeps sending.
    let writer_stopped = CancellationToken::new();

    let write_timeout = config.write_timeout;
    let writer_peer = ctx.peer.clone();
    let writer_guard = writer_stopped.clone().drop_guard();
    let mut writer_task = tokio::spawn(async move {
        let _stopped = writer_guard;
        while let Some(envelope) = out_rx.recv().await {
            match tokio::time::timeout(write_timeout, codec.write_message(&mut writer, &envelope))
                .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::debug!(%err, "ipc write failed");
                    break;
                }
                Err(_) => {
                    tracing::warn!(
                        peer = %writer_peer,
                        timeout_secs = write_timeout.as_secs_f64(),
                        "ipc client stopped reading; closing the session"
                    );
                    break;
                }
            }
        }
    });

    let in_flight = Arc::new(Semaphore::new(config.max_in_flight_requests.max(1)));
    let mut requests = JoinSet::new();
    let mut subscriptions: HashMap<SubscriptionId, JoinHandle<()>> = HashMap::new();
    let mut next_subscription = 1u64;

    loop {
        while requests.try_join_next().is_some() {}
        let read = tokio::select! {
            biased;
            () = writer_stopped.cancelled() => break,
            read = codec.read_message(&mut reader) => read,
        };
        let envelope: Envelope = match read {
            Ok(Some(envelope)) => envelope,
            Ok(None) => break,
            Err(err) => {
                tracing::debug!(peer = %ctx.peer, %err, "ipc read failed; closing");
                break;
            }
        };
        if envelope.version != version {
            tracing::warn!(peer = %ctx.peer, got = envelope.version, negotiated = version, "envelope version mismatch; closing");
            let _ = out_tx
                .send(error_envelope(
                    version,
                    envelope.id,
                    ErrorCode::VersionMismatch,
                    "envelope version differs from negotiated version",
                ))
                .await;
            break;
        }
        let id = envelope.id;
        match envelope.message {
            Message::Request(request) => {
                let permit = tokio::select! {
                    biased;
                    () = writer_stopped.cancelled() => break,
                    permit = Arc::clone(&in_flight).acquire_owned() => permit,
                };
                let Ok(permit) = permit else {
                    break;
                };
                let dispatcher = Arc::clone(&dispatcher);
                let ctx = Arc::clone(&ctx);
                let out_tx = out_tx.clone();
                requests.spawn(async move {
                    let response = dispatcher.handle_request(&request, &ctx).await;
                    let response = PeerCompat::new(version).adapt_reply(&request.pillar, response);
                    let _ = out_tx.send(response_envelope(version, id, response)).await;
                    drop(permit);
                });
            }
            Message::Subscribe(subscribe) => {
                subscriptions.retain(|_, task| !task.is_finished());
                if subscriptions.len() >= config.max_subscriptions {
                    let _ = out_tx
                        .send(error_envelope(
                            version,
                            id,
                            ErrorCode::ResourceExhausted,
                            "too many subscriptions on this connection",
                        ))
                        .await;
                    continue;
                }
                match dispatcher.open_subscription(&subscribe, &ctx).await {
                    Ok(mut events) => {
                        let subscription = SubscriptionId(next_subscription);
                        next_subscription += 1;
                        if out_tx
                            .send(response_envelope(
                                version,
                                id,
                                Response::Subscribed { subscription },
                            ))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        let out_tx = out_tx.clone();
                        let task = tokio::spawn(async move {
                            while let Some(body) = events.recv().await {
                                let push = Message::Event(EventPush { subscription, body });
                                if out_tx
                                    .send(Envelope::with_version(version, 0, push))
                                    .await
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });
                        subscriptions.insert(subscription, task);
                    }
                    Err(err) => {
                        let _ = out_tx
                            .send(response_envelope(version, id, Response::Error(err)))
                            .await;
                    }
                }
            }
            Message::Unsubscribe(unsubscribe) => {
                let reply = match subscriptions.remove(&unsubscribe.subscription) {
                    Some(task) => {
                        task.abort();
                        Response::Unsubscribed
                    }
                    None => Response::Error(RemoteError::new(
                        ErrorCode::UnknownSubscription,
                        format!(
                            "subscription {} is not open on this connection",
                            unsubscribe.subscription.0
                        ),
                    )),
                };
                let _ = out_tx.send(response_envelope(version, id, reply)).await;
            }
            Message::Response(_) | Message::Event(_) => {
                tracing::warn!(peer = %ctx.peer, "client sent an agent-to-client message kind; closing");
                break;
            }
        }
    }

    for (_, task) in subscriptions.drain() {
        task.abort();
    }
    requests.abort_all();
    while requests.join_next().await.is_some() {}
    drop(out_tx);
    if tokio::time::timeout(Duration::from_secs(1), &mut writer_task)
        .await
        .is_err()
    {
        tracing::debug!("ipc writer did not drain in time");
        writer_task.abort();
    }
    tracing::info!(peer = %ctx.peer, "ipc client disconnected");
}

#[cfg(test)]
mod tests;
