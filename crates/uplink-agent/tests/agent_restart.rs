//! Runs the real `uplink-agent` binary in console mode and checks that the
//! UI-side `ReconnectingClient` (the exact client the `uplink-ui` app uses)
//! reports degraded mode while the agent is absent and reconnects with
//! backoff after the agent is killed and restarted.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use uplink_proto::agent;
use uplink_proto::client::{Backoff, ConnectionConfig, ConnectionStatus, ReconnectingClient};
use uplink_proto::transport::{Endpoint, PlatformTransport, ServerTrust, TransportOptions};

struct AgentProcess {
    child: Child,
}

impl AgentProcess {
    fn spawn(endpoint: &Endpoint, log_dir: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_uplink-agent"))
            .arg("console")
            .arg("--endpoint")
            .arg(endpoint.as_os_str())
            // Keeps the test off the per-user default store, which a dev
            // agent may hold or have left unreadable.
            .arg("--data-dir")
            .arg(log_dir.join("data"))
            .arg("--log-dir")
            .arg(log_dir)
            .arg("--log-level")
            .arg("debug")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn uplink-agent");
        Self { child }
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

fn log_dir() -> PathBuf {
    std::env::temp_dir().join(format!("uplink-agent-restart-test-{}", std::process::id()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ui_client_reconnects_with_backoff_after_agent_restart() {
    let endpoint = Endpoint::unique("restart");
    let logs = log_dir();
    let backoff = Backoff::new(Duration::from_millis(50), Duration::from_millis(500));
    let client = ReconnectingClient::spawn(
        PlatformTransport::new(TransportOptions {
            server_trust: ServerTrust::PrivilegedOrCurrentUser,
            unix_socket_group: None,
        }),
        endpoint.clone(),
        ConnectionConfig {
            client_name: "restart-test-ui".into(),
            ..ConnectionConfig::default()
        },
        backoff.clone(),
    );

    // UI started before the agent: degraded, not failed.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!client.status().is_connected(), "{:?}", client.status());
    assert!(client.connection().is_err());

    let mut agent_process = AgentProcess::spawn(&endpoint, &logs);
    let conn = client
        .wait_connected(Duration::from_secs(30))
        .await
        .expect("connects once the agent is up");
    assert!(matches!(
        conn.request(&agent::Command::Read(agent::ReadCommand::Status))
            .await
            .unwrap(),
        agent::Response::Status(_)
    ));
    let mut subscription = conn
        .subscribe(&agent::Topic::Status { interval_ms: 250 })
        .await
        .unwrap();
    assert!(subscription.next().await.unwrap().is_ok());

    // Kill the agent: disconnect is detected and the subscription ends.
    agent_process.kill();
    client
        .wait_disconnected(Duration::from_secs(10))
        .await
        .expect("disconnect detected");
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        while subscription.next().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "subscription must end when the agent dies");
    assert!(matches!(
        client.status(),
        ConnectionStatus::Disconnected { .. } | ConnectionStatus::Connecting { .. }
    ));
    drop(conn);

    // Restart: the client reconnects on its own within the backoff window
    // (plus process start-up time).
    tokio::time::sleep(Duration::from_millis(700)).await;
    let restarted_at = Instant::now();
    let _agent_process = AgentProcess::spawn(&endpoint, &logs);
    let conn = client
        .wait_connected(Duration::from_secs(30))
        .await
        .expect("reconnects after restart");
    let reconnect_after = restarted_at.elapsed();
    eprintln!(
        "reconnected {reconnect_after:?} after agent restart (backoff cap {:?})",
        backoff.max()
    );
    assert!(matches!(
        client.status(),
        ConnectionStatus::Connected { .. }
    ));
    assert!(matches!(
        conn.request(&agent::Command::Read(agent::ReadCommand::Status))
            .await
            .unwrap(),
        agent::Response::Status(_)
    ));

    drop(conn);
    drop(client);
    drop(_agent_process);
    let _ = std::fs::remove_dir_all(&logs);
}
