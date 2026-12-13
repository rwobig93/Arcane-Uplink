//! Privileged ETW tests for the Windows network collector.
//!
//! All tests are `#[ignore]`: they need an ETW real-time session, which
//! requires Administrator (or "Performance Log Users"). Run from an elevated
//! terminal at the repo root:
//!
//! ```text
//! cargo test -p uplink-collectors --test network_windows_elevated -- --ignored --nocapture --test-threads=1
//! ```
//!
//! They cover what the unelevated suite cannot: stale session cleanup,
//! byte attribution accuracy (5%), `EventsLost` under sustained ~200 Mbps
//! load, collector CPU (< 2%), and DNS-Client answers. Loopback traffic is
//! used so no external network is needed except for the DNS test; whether
//! Kernel-Network reports loopback TCP is itself part of what these verify.
#![allow(clippy::unwrap_used)]
#![cfg(windows)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use uplink_collectors::network::common::{
    DnsObservation, DnsObserver, FlowActivity, FlowEvent, FlowSource,
};
use uplink_collectors::network::windows::etw::{
    query_session_stats, EtwDnsObserver, EtwFlowSource, EtwSession,
};
use uplink_proto::network::CollectionMode;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Separate name so running these never stops a live agent's session.
const TEST_SESSION: &str = "ArcaneUplink-Net-Test";
const LOAD_CHILD_ENV: &str = "UPLINK_NET_LOAD_SECS";

/// Serves `body_len` bytes to every connection as a minimal HTTP response.
fn http_server(body_len: usize) -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 4_096];
            let _ = stream.read(&mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes());
            let chunk = vec![0x5Au8; 64 * 1_024];
            let mut left = body_len;
            while left > 0 {
                let n = left.min(chunk.len());
                if stream.write_all(&chunk[..n]).is_err() {
                    break;
                }
                left -= n;
            }
        }
    });
    (port, handle)
}

fn process_cpu_100ns() -> u64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: current-process handle and valid out pointers.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.unwrap();
    let ticks = |ft: FILETIME| (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    ticks(k) + ticks(u)
}

#[test]
#[ignore = "requires elevation (ETW real-time session)"]
fn stale_session_with_same_name_is_replaced_without_manual_cleanup() {
    let first = EtwSession::new(TEST_SESSION);
    first.ensure_started().expect("first session starts");
    assert!(query_session_stats(TEST_SESSION).is_ok());

    // Simulates a crashed previous instance still owning the name.
    let second = EtwSession::new(TEST_SESSION);
    second
        .ensure_started()
        .expect("second start stops the stale session first");
    assert!(second.is_running());
    let stats = second.refresh_stats().expect("stats for the new session");
    eprintln!("session stats after restart: {stats:?}");
    second.release_if_idle().unwrap();
    assert!(
        query_session_stats(TEST_SESSION).is_err(),
        "session stopped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires elevation (ETW real-time session)"]
async fn etw_attributes_curl_download_bytes_to_curl_within_5_percent() {
    const BODY: usize = 50 * 1_024 * 1_024;
    let session = EtwSession::new(TEST_SESSION);
    let source = EtwFlowSource::new(Arc::clone(&session));
    let (tx, mut rx) = mpsc::channel::<FlowEvent>(65_536);
    source.start(tx).await.expect("ETW flow source starts");
    assert_eq!(source.capabilities().mode, CollectionMode::Full);
    tokio::time::sleep(Duration::from_secs(1)).await;

    let (port, server) = http_server(BODY);
    let status = tokio::task::spawn_blocking(move || {
        let mut child = std::process::Command::new(r"C:\Windows\System32\curl.exe")
            .args(["-s", "-o", "NUL"])
            .arg(format!("http://127.0.0.1:{port}/"))
            .spawn()
            .unwrap();
        let pid = child.id();
        (pid, child.wait().unwrap())
    })
    .await
    .unwrap();
    let (curl_pid, exit) = status;
    assert!(exit.success());
    server.join().unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    source.stop().await.unwrap();

    let mut received = 0u64;
    let mut events = 0usize;
    while let Ok(event) = rx.try_recv() {
        if event.key.process.pid == curl_pid && event.key.remote_port == port {
            events += 1;
            if let FlowActivity::Received { bytes } = event.activity {
                received += bytes;
            }
        }
    }
    let counters = session.counters();
    eprintln!("curl pid {curl_pid}: {events} events, {received} bytes received, {counters:?}");
    let error = (received as f64 - BODY as f64).abs() / BODY as f64;
    assert!(
        error <= 0.05,
        "received {received} vs {BODY} ({:.2}% off)",
        error * 100.0
    );
}

/// Child-process load generator for the CPU/EventsLost test; no-op unless
/// spawned with `UPLINK_NET_LOAD_SECS`. Paces ~200 Mbps over loopback.
#[test]
#[ignore = "helper spawned by sustained_load_keeps_events_lost_zero_and_cpu_under_2_percent"]
fn load_generator_child() {
    let Ok(secs) = std::env::var(LOAD_CHILD_ENV) else {
        return;
    };
    let secs: u64 = secs.parse().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let sink = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 256 * 1_024];
        while matches!(stream.read(&mut buf), Ok(n) if n > 0) {}
    });
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let chunk = vec![0xA5u8; 64 * 1_024];
    let bytes_per_sec = 200_000_000 / 8;
    let start = Instant::now();
    let mut sent = 0usize;
    while start.elapsed() < Duration::from_secs(secs) {
        client.write_all(&chunk).unwrap();
        sent += chunk.len();
        let due = Duration::from_secs_f64(sent as f64 / bytes_per_sec as f64);
        if let Some(wait) = due.checked_sub(start.elapsed()) {
            std::thread::sleep(wait);
        }
    }
    drop(client);
    sink.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires elevation (ETW real-time session)"]
async fn sustained_load_keeps_events_lost_zero_and_cpu_under_2_percent() {
    const SECS: u64 = 30;
    let session = EtwSession::new(TEST_SESSION);
    let source = EtwFlowSource::new(Arc::clone(&session));
    let (tx, mut rx) = mpsc::channel::<FlowEvent>(65_536);
    source.start(tx).await.expect("ETW flow source starts");
    // Consume like the monitor pump does.
    let drain = tokio::spawn(async move {
        let mut n = 0u64;
        while rx.recv().await.is_some() {
            n += 1;
        }
        n
    });

    let cpu_before = process_cpu_100ns();
    let wall = Instant::now();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "load_generator_child",
            "--nocapture",
        ])
        .env(LOAD_CHILD_ENV, SECS.to_string())
        .spawn()
        .unwrap();
    let exit = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert!(exit.success());
    let stats = session.refresh_stats().unwrap();
    let cpu_ticks = process_cpu_100ns() - cpu_before;
    let elapsed = wall.elapsed();
    source.stop().await.unwrap();
    let delivered = drain.await.unwrap();

    let cpus = std::thread::available_parallelism().unwrap().get() as f64;
    let cpu_percent = (cpu_ticks as f64 / 10_000_000.0) / (elapsed.as_secs_f64() * cpus) * 100.0;
    eprintln!(
        "stats {stats:?}; counters {:?}; delivered {delivered}; collector CPU {cpu_percent:.3}% of {cpus} logical CPUs",
        session.counters()
    );
    assert_eq!(stats.events_lost, 0, "EventsLost under sustained load");
    assert_eq!(stats.real_time_buffers_lost, 0);
    assert_eq!(session.counters().channel_dropped, 0);
    assert!(cpu_percent < 2.0, "collector CPU {cpu_percent:.3}%");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires elevation (ETW real-time session) and internet DNS"]
async fn dns_client_answers_are_observed_for_the_querying_process() {
    let session = EtwSession::new(TEST_SESSION);
    let observer = EtwDnsObserver::new(Arc::clone(&session));
    let (tx, mut rx) = mpsc::channel::<DnsObservation>(4_096);
    observer.start(tx).await.expect("DNS observer starts");
    tokio::time::sleep(Duration::from_secs(1)).await;

    let host = "www.microsoft.com";
    let output = std::process::Command::new(r"C:\Windows\System32\curl.exe")
        .args(["-s", "-o", "NUL", "--max-time", "15", "-I"])
        .arg(format!("https://{host}/"))
        .spawn()
        .unwrap();
    let curl_pid = output.id();
    let _ = tokio::task::spawn_blocking(move || {
        let mut child = output;
        child.wait()
    })
    .await;

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut found = None;
    while Instant::now() < deadline && found.is_none() {
        match tokio::time::timeout(Duration::from_millis(500), rx.recv()).await {
            Ok(Some(observation)) if observation.query.eq_ignore_ascii_case(host) => {
                found = Some(observation)
            }
            _ => {}
        }
    }
    observer.stop().await.unwrap();
    let observation = found.expect("DNS-Client answer observed");
    eprintln!("observation {observation:?} (curl pid {curl_pid})");
    assert!(!observation.answers.is_empty());
}
