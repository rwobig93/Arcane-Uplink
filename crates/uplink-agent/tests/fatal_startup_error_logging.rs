//! A fatal startup error (e.g. a failed IPC bind) must reach the log file,
//! not only `eprintln!` - the perf harness (and any other caller starting
//! the agent hidden) discards stderr, which previously made the failure
//! disappear entirely. See `crates/uplink-agent/src/main.rs` and
//! `temp/finished/4-8-agent-sampler-health-visibility.md`.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use uplink_proto::transport::{Endpoint, PlatformTransport, Transport, TransportOptions};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fatal_bind_error_is_logged_even_when_stderr_is_discarded() {
    let endpoint = Endpoint::unique("fatal-startup-log-test");
    let log_dir = std::env::temp_dir().join(format!(
        "uplink-agent-fatal-log-test-{}",
        std::process::id()
    ));
    let data_dir = std::env::temp_dir().join(format!(
        "uplink-agent-fatal-data-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&log_dir);
    let _ = std::fs::remove_dir_all(&data_dir);
    std::fs::create_dir_all(&log_dir).expect("create log dir");

    // Occupy the endpoint first so the agent's own bind deterministically
    // fails (Windows named pipes are bound with FILE_FLAG_FIRST_PIPE_INSTANCE
    // and Unix sockets are exclusive-create), the same failure mode as two
    // agents racing for one endpoint or a stale listener left behind.
    let transport = PlatformTransport::new(TransportOptions::default());
    let _listener = transport
        .bind(&endpoint)
        .expect("test harness must win the bind race");

    // Started exactly like the perf harness starts it hidden: stdout/stderr
    // both discarded, nothing to see the eprintln! on.
    let status = Command::new(env!("CARGO_BIN_EXE_uplink-agent"))
        .arg("console")
        .arg("--endpoint")
        .arg(endpoint.as_os_str())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--log-dir")
        .arg(&log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn uplink-agent");
    assert!(
        !status.success(),
        "agent must fail to start when the endpoint is already bound"
    );

    // Give the non-blocking file writer a moment to flush before reading.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let log_contents = read_all_logs(&log_dir);
    assert!(
        log_contents.contains("uplink-agent failed to start"),
        "fatal startup error must land in the log file, not just stderr; log contents:\n{log_contents}"
    );
    assert!(
        log_contents.contains("binding ipc endpoint"),
        "the log entry should carry the real error, not just a generic message; log contents:\n{log_contents}"
    );

    let _ = std::fs::remove_dir_all(&log_dir);
    let _ = std::fs::remove_dir_all(&data_dir);
}

fn read_all_logs(log_dir: &PathBuf) -> String {
    let mut combined = String::new();
    if let Ok(entries) = std::fs::read_dir(log_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                combined.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    combined
}
