//! Protocol version handshake.
//!
//! Sequence (each message is one frame, limited to
//! [`crate::codec::HANDSHAKE_MAX_FRAME_LEN`]):
//!
//! 1. client -> agent: [`ClientHello`] (magic + supported versions)
//! 2. agent -> client: [`ServerHello::Accepted`] with the negotiated version,
//!    or [`ServerHello::Rejected`] after which the agent closes the
//!    connection.
//!
//! Neither side processes any [`crate::envelope::Envelope`] before step 2
//! succeeds. The agent also resolves and authorises the peer's OS identity
//! between steps 1 and 2 (Windows impersonation requires a message to have
//! been read first).

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::codec::{FrameCodec, FrameError};

/// Current protocol version. 3 is the 1.0 baseline: it added resource metrics
/// a version 2 peer cannot decode in a series list (see [`crate::compat`]).
/// 2 added `events::Criticality::Notify`; under 1, `Event` meant what `Notify`
/// means now.
pub const PROTOCOL_VERSION: u16 = 3;

/// The version before [`PROTOCOL_VERSION`], still accepted so an app and a
/// service one release apart keep working. [`crate::compat::PeerCompat`]
/// adapts what is sent to such a peer. Anything older is refused.
pub const PREVIOUS_PROTOCOL_VERSION: u16 = 2;

/// Every protocol version this build can speak, oldest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u16] = &[PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION];

/// Fixed marker so a stray non-Arcane-Uplink client is rejected immediately.
pub const PROTOCOL_MAGIC: &str = "arcane-uplink/ipc";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub magic: String,
    pub supported_versions: Vec<u16>,
    /// Free-form client label, logged by the agent (not trusted).
    pub client_name: String,
}

impl ClientHello {
    pub fn new(client_name: impl Into<String>) -> Self {
        Self {
            magic: PROTOCOL_MAGIC.to_string(),
            supported_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            client_name: client_name.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerHello {
    Accepted {
        version: u16,
        agent_version: String,
    },
    Rejected {
        reason: HandshakeRejection,
        server_supported: Vec<u16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandshakeRejection {
    /// The hello frame could not be decoded.
    Malformed,
    /// The hello carried the wrong [`PROTOCOL_MAGIC`].
    BadMagic,
    /// No protocol version in common.
    VersionMismatch,
    /// The peer's OS identity could not be resolved or is not allowed to
    /// connect at all.
    Unauthorized,
}

/// Result of a successful client-side handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    pub version: u16,
    pub agent_version: String,
}

#[derive(Debug, Error)]
pub enum HandshakeError {
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("peer closed the connection during the handshake")]
    Closed,
    #[error("agent rejected the handshake: {reason:?} (agent supports {server_supported:?})")]
    Rejected {
        reason: HandshakeRejection,
        server_supported: Vec<u16>,
    },
    #[error("agent selected protocol version {0}, which this client does not support")]
    UnsupportedSelection(u16),
}

/// Which half needs an update when the app and the service have no protocol
/// version in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutdatedSide {
    /// The service only speaks versions older than this build accepts.
    Service,
    /// The service only speaks versions newer than this build knows.
    App,
}

impl OutdatedSide {
    /// Compares the versions a rejecting agent listed with this build's.
    pub fn from_server_supported(server_supported: &[u16]) -> Option<Self> {
        let ours = SUPPORTED_PROTOCOL_VERSIONS;
        let (theirs_oldest, theirs_newest) = (
            server_supported.iter().min()?,
            server_supported.iter().max()?,
        );
        if theirs_newest < ours.iter().min()? {
            Some(Self::Service)
        } else if theirs_oldest > ours.iter().max()? {
            Some(Self::App)
        } else {
            None
        }
    }

    /// Recovers the side from the text of a [`HandshakeError::Rejected`]
    /// version mismatch, the only form a connection status carries it in.
    pub fn from_error_text(text: &str) -> Option<Self> {
        let marker = format!(
            "agent rejected the handshake: {:?} (agent supports [",
            HandshakeRejection::VersionMismatch
        );
        let (_, rest) = text.split_once(&marker)?;
        let (list, _) = rest.split_once(']')?;
        let versions = list
            .split(',')
            .map(|version| version.trim().parse::<u16>())
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Self::from_server_supported(&versions)
    }
}

/// Highest version present in both lists.
pub fn negotiate(client: &[u16], server: &[u16]) -> Option<u16> {
    client.iter().copied().filter(|v| server.contains(v)).max()
}

/// Server-side decision for a received [`ClientHello`]. The agent calls this
/// only after the peer's identity has been admitted.
pub fn evaluate_client_hello(
    hello: &ClientHello,
    server_supported: &[u16],
) -> Result<u16, HandshakeRejection> {
    if hello.magic != PROTOCOL_MAGIC {
        return Err(HandshakeRejection::BadMagic);
    }
    negotiate(&hello.supported_versions, server_supported)
        .ok_or(HandshakeRejection::VersionMismatch)
}

/// Reads the client's hello frame. A decode failure maps to
/// `HandshakeError::Frame(FrameError::Decode(_))`, which the server answers
/// with [`HandshakeRejection::Malformed`].
pub async fn read_client_hello<S>(stream: &mut S) -> Result<ClientHello, HandshakeError>
where
    S: AsyncRead + Unpin + ?Sized,
{
    FrameCodec::handshake()
        .read_message(stream)
        .await?
        .ok_or(HandshakeError::Closed)
}

/// Sends the server's handshake reply.
pub async fn write_server_hello<S>(
    stream: &mut S,
    hello: &ServerHello,
) -> Result<(), HandshakeError>
where
    S: AsyncWrite + Unpin + ?Sized,
{
    Ok(FrameCodec::handshake().write_message(stream, hello).await?)
}

/// Client side of the handshake: send `hello`, await the agent's decision.
pub async fn client_handshake<S>(
    stream: &mut S,
    hello: &ClientHello,
) -> Result<Negotiated, HandshakeError>
where
    S: AsyncRead + AsyncWrite + Unpin + ?Sized,
{
    let codec = FrameCodec::handshake();
    codec.write_message(stream, hello).await?;
    let reply: ServerHello = codec
        .read_message(stream)
        .await?
        .ok_or(HandshakeError::Closed)?;
    match reply {
        ServerHello::Accepted {
            version,
            agent_version,
        } => {
            if !hello.supported_versions.contains(&version) {
                return Err(HandshakeError::UnsupportedSelection(version));
            }
            Ok(Negotiated {
                version,
                agent_version,
            })
        }
        ServerHello::Rejected {
            reason,
            server_supported,
        } => Err(HandshakeError::Rejected {
            reason,
            server_supported,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiate_picks_highest_common_version() {
        assert_eq!(negotiate(&[1, 2, 3], &[2, 3, 4]), Some(3));
        assert_eq!(negotiate(&[1], &[1]), Some(1));
        assert_eq!(negotiate(&[1, 2], &[3, 4]), None);
        assert_eq!(negotiate(&[], &[1]), None);
    }

    #[test]
    fn hello_with_wrong_magic_or_versions_is_rejected() {
        let mut hello = ClientHello::new("test");
        assert_eq!(
            evaluate_client_hello(&hello, SUPPORTED_PROTOCOL_VERSIONS),
            Ok(PROTOCOL_VERSION)
        );

        hello.supported_versions = vec![99];
        assert_eq!(
            evaluate_client_hello(&hello, SUPPORTED_PROTOCOL_VERSIONS),
            Err(HandshakeRejection::VersionMismatch)
        );

        hello.magic = "http/1.1".into();
        assert_eq!(
            evaluate_client_hello(&hello, SUPPORTED_PROTOCOL_VERSIONS),
            Err(HandshakeRejection::BadMagic)
        );
    }

    /// The current and the previous version are accepted; a version 1 client
    /// (three-level criticality, two versions back) is refused, and this
    /// build never offers version 1.
    #[test]
    fn only_the_current_and_previous_versions_are_accepted() {
        assert_eq!(PROTOCOL_VERSION, 3);
        assert_eq!(PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION - 1);
        assert_eq!(
            SUPPORTED_PROTOCOL_VERSIONS,
            &[PREVIOUS_PROTOCOL_VERSION, PROTOCOL_VERSION]
        );
        let mut old = ClientHello::new("v1-client");
        old.supported_versions = vec![1];
        assert_eq!(
            evaluate_client_hello(&old, SUPPORTED_PROTOCOL_VERSIONS),
            Err(HandshakeRejection::VersionMismatch)
        );
        old.supported_versions = vec![PREVIOUS_PROTOCOL_VERSION];
        assert_eq!(
            evaluate_client_hello(&old, SUPPORTED_PROTOCOL_VERSIONS),
            Ok(PREVIOUS_PROTOCOL_VERSION)
        );
    }

    #[test]
    fn a_version_mismatch_names_the_outdated_side() {
        assert_eq!(
            OutdatedSide::from_server_supported(&[1]),
            Some(OutdatedSide::Service)
        );
        assert_eq!(
            OutdatedSide::from_server_supported(&[PROTOCOL_VERSION + 1, PROTOCOL_VERSION + 2]),
            Some(OutdatedSide::App)
        );
        assert_eq!(
            OutdatedSide::from_server_supported(SUPPORTED_PROTOCOL_VERSIONS),
            None
        );
        assert_eq!(OutdatedSide::from_server_supported(&[]), None);

        let text = |server_supported: Vec<u16>| {
            crate::client::ClientError::from(HandshakeError::Rejected {
                reason: HandshakeRejection::VersionMismatch,
                server_supported,
            })
            .to_string()
        };
        assert_eq!(
            OutdatedSide::from_error_text(&text(vec![1])),
            Some(OutdatedSide::Service)
        );
        assert_eq!(
            OutdatedSide::from_error_text(&text(vec![PROTOCOL_VERSION + 1])),
            Some(OutdatedSide::App)
        );
        assert_eq!(OutdatedSide::from_error_text("connection closed"), None);
        let unauthorized = HandshakeError::Rejected {
            reason: HandshakeRejection::Unauthorized,
            server_supported: vec![1],
        };
        assert_eq!(
            OutdatedSide::from_error_text(&unauthorized.to_string()),
            None
        );
    }

    #[tokio::test]
    async fn version_mismatch_is_rejected_before_any_envelope() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        let server_task = tokio::spawn(async move {
            let hello = read_client_hello(&mut server).await.unwrap();
            let reply = match evaluate_client_hello(&hello, &[1]) {
                Ok(version) => ServerHello::Accepted {
                    version,
                    agent_version: "test".into(),
                },
                Err(reason) => ServerHello::Rejected {
                    reason,
                    server_supported: vec![1],
                },
            };
            write_server_hello(&mut server, &reply).await.unwrap();
            // Server must close after rejecting: the next read sees EOF or a
            // dropped stream, never an envelope.
            drop(server);
        });

        let mut hello = ClientHello::new("future-client");
        hello.supported_versions = vec![2, 3];
        let err = client_handshake(&mut client, &hello).await.unwrap_err();
        match err {
            HandshakeError::Rejected {
                reason,
                server_supported,
            } => {
                assert_eq!(reason, HandshakeRejection::VersionMismatch);
                assert_eq!(server_supported, vec![1]);
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        server_task.await.unwrap();
        assert!(FrameCodec::default()
            .read_frame(&mut client)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn client_rejects_a_version_it_did_not_offer() {
        let (mut client, mut server) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let _ = read_client_hello(&mut server).await.unwrap();
            write_server_hello(
                &mut server,
                &ServerHello::Accepted {
                    version: 42,
                    agent_version: "rogue".into(),
                },
            )
            .await
            .unwrap();
        });
        let err = client_handshake(&mut client, &ClientHello::new("c"))
            .await
            .unwrap_err();
        assert!(matches!(err, HandshakeError::UnsupportedSelection(42)));
    }

    #[tokio::test]
    async fn oversized_hello_is_refused_before_buffering() {
        let (mut client, mut server) = tokio::io::duplex(64);
        tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let _ = client.write_all(&(1_000_000u32).to_le_bytes()).await;
        });
        let err = read_client_hello(&mut server).await.unwrap_err();
        assert!(matches!(
            err,
            HandshakeError::Frame(FrameError::TooLarge { .. })
        ));
    }
}
