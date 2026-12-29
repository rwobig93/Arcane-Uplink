//! A fatal startup error (e.g. a failed IPC bind) must reach the log file,
//! not only `eprintln!` - the perf harness (and any other caller starting
//! the agent hidden) discards stderr, which previously made the failure
//! disappear entirely. See `crates/uplink-agent/src/main.rs`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

/// Started exactly like the perf harness starts it hidden: stdout/stderr both
/// discarded, nothing to see the eprintln! on.
fn run_console(endpoint: &Path, data_dir: &Path, log_dir: &Path) -> ExitStatus {
    let status = Command::new(env!("CARGO_BIN_EXE_uplink-agent"))
        .arg("console")
        .arg("--endpoint")
        .arg(endpoint)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--log-dir")
        .arg(log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn uplink-agent");
    // Give the non-blocking file writer a moment to flush before reading.
    std::thread::sleep(Duration::from_millis(300));
    status
}

/// Holds the lock a running agent has on its data folder. The endpoint cannot
/// be created, so an agent that ignores the lock ends too instead of hanging.
#[test]
fn a_second_agent_on_one_data_folder_ends_with_a_clear_fatal_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (data_dir, log_dir) = (dir.path().join("data"), dir.path().join("logs"));
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    let running = std::fs::File::create(data_dir.join("agent.lock")).expect("create lock file");
    running.try_lock().expect("hold the lock");

    let endpoint = data_dir.join("missing").join("agent.sock");
    let status = run_console(&endpoint, &data_dir, &log_dir);

    assert!(!status.success());
    let fatal = std::fs::read_to_string(log_dir.join("uplink-agent-fatal.log")).expect("fatal log");
    assert!(
        fatal.contains("is in use by another agent") && fatal.contains("--data-dir"),
        "{fatal}"
    );
    assert!(!data_dir.join("store.db").exists());
}

#[test]
fn fatal_bind_error_is_logged_even_when_stderr_is_discarded() {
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

    // No pipe or socket can be created under this name. A name that is merely
    // taken is retried, so it would not end the start.
    let endpoint = data_dir.join("missing").join("agent.sock");

    let status = run_console(&endpoint, &data_dir, &log_dir);
    assert!(
        !status.success(),
        "agent must fail to start when the endpoint cannot be created"
    );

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
