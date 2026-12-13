//! Which app and service versions connect: the current protocol version and the
//! one before it do, anything older or newer is refused with a version
//! mismatch that names the half to update.
#![allow(clippy::unwrap_used)]

use uplink_proto::handshake::{
    client_handshake, evaluate_client_hello, read_client_hello, write_server_hello, ClientHello,
    HandshakeError, HandshakeRejection, OutdatedSide, ServerHello, PREVIOUS_PROTOCOL_VERSION,
    PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS,
};

const CURRENT: u16 = PROTOCOL_VERSION;
const PREVIOUS: u16 = PREVIOUS_PROTOCOL_VERSION;

fn hello(versions: &[u16]) -> ClientHello {
    ClientHello {
        supported_versions: versions.to_vec(),
        ..ClientHello::new("test-ui")
    }
}

/// Runs a handshake against a server that accepts `server_supported`.
async fn handshake(client: &[u16], server_supported: &[u16]) -> Result<u16, HandshakeError> {
    let (mut client_end, mut server_end) = tokio::io::duplex(4096);
    let server_supported = server_supported.to_vec();
    let server = tokio::spawn(async move {
        let hello = read_client_hello(&mut server_end).await.unwrap();
        let reply = match evaluate_client_hello(&hello, &server_supported) {
            Ok(version) => ServerHello::Accepted {
                version,
                agent_version: "test".into(),
            },
            Err(reason) => ServerHello::Rejected {
                reason,
                server_supported,
            },
        };
        write_server_hello(&mut server_end, &reply).await.unwrap();
    });
    let result = client_handshake(&mut client_end, &hello(client))
        .await
        .map(|negotiated| negotiated.version);
    server.await.unwrap();
    result
}

#[tokio::test]
async fn the_previous_version_alone_negotiates_the_previous_version() {
    assert_eq!(
        handshake(&[PREVIOUS], SUPPORTED_PROTOCOL_VERSIONS)
            .await
            .unwrap(),
        PREVIOUS
    );
}

#[tokio::test]
async fn current_and_previous_negotiate_the_current_version() {
    assert_eq!(
        handshake(&[CURRENT, PREVIOUS], SUPPORTED_PROTOCOL_VERSIONS)
            .await
            .unwrap(),
        CURRENT
    );
    assert_eq!(
        handshake(SUPPORTED_PROTOCOL_VERSIONS, SUPPORTED_PROTOCOL_VERSIONS)
            .await
            .unwrap(),
        CURRENT
    );
}

/// This build as the app, against a service that only knows the previous
/// version.
#[tokio::test]
async fn this_app_talks_to_a_previous_version_service() {
    assert_eq!(
        handshake(SUPPORTED_PROTOCOL_VERSIONS, &[PREVIOUS])
            .await
            .unwrap(),
        PREVIOUS
    );
}

async fn rejected(client: &[u16], server_supported: &[u16]) -> HandshakeError {
    let err = handshake(client, server_supported).await.unwrap_err();
    match &err {
        HandshakeError::Rejected { reason, .. } => {
            assert_eq!(*reason, HandshakeRejection::VersionMismatch);
        }
        other => panic!("expected a version mismatch, got {other:?}"),
    }
    err
}

#[tokio::test]
async fn two_versions_back_is_refused_and_names_the_app() {
    // An app on CURRENT - 2 reaches this service: the agent refuses it. The
    // older app's own wording is fixed; what this build can do is name the
    // side when it is the app, as below.
    rejected(&[CURRENT - 2], SUPPORTED_PROTOCOL_VERSIONS).await;

    // This app reaches a service two versions ahead of it.
    let err = rejected(SUPPORTED_PROTOCOL_VERSIONS, &[CURRENT + 2, CURRENT + 1]).await;
    assert_eq!(
        OutdatedSide::from_error_text(&uplink_proto::client::ClientError::from(err).to_string()),
        Some(OutdatedSide::App)
    );
}

#[tokio::test]
async fn a_service_two_versions_back_is_refused_and_named() {
    let err = rejected(SUPPORTED_PROTOCOL_VERSIONS, &[CURRENT - 2]).await;
    assert_eq!(
        OutdatedSide::from_error_text(&uplink_proto::client::ClientError::from(err).to_string()),
        Some(OutdatedSide::Service)
    );
}

#[tokio::test]
async fn a_future_version_alone_is_refused() {
    rejected(&[CURRENT + 1], SUPPORTED_PROTOCOL_VERSIONS).await;
}
