//! Spike 0-3: Windows ETW network collection feasibility.
//! See temp/finished/0-3-spike-windows-etw-network.md for the brief and
//! temp/research/spike-0-3-results.md for the findings this binary produced.
//!
//! Subcommands:
//!   snapshot        - non-privileged: GetExtendedTcpTable/UdpTable + process
//!                      identity + svchost service resolution. Safe to run
//!                      as a standard user.
//!   etw-attempt     - attempts to start the ArcaneUplink-Net real-time ETW
//!                      session twice in a row (restart-loop check) and
//!                      records the exact success/failure behavior. This is
//!                      expected to fail with access-denied when not
//!                      elevated - that failure mode is itself the result.
//!   full-run        - the full validation (ETW capture + PID-mismatch +
//!                      EventsLost + CPU overhead + QUIC/UDP443 probe +
//!                      svchost attribution), meant to be run elevated via
//!                      run-elevated.ps1. Writes a JSON results file.

mod etwnet;
mod loadgen;
mod netsnapshot;
mod procinfo;
mod rawstats;
mod selfstats;
mod svc;

use std::time::Duration;

use serde::Serialize;
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("snapshot");

    match cmd {
        "snapshot" => cmd_snapshot(),
        "etw-attempt" => cmd_etw_attempt(),
        "full-run" => {
            let duration_secs: u64 = args
                .iter()
                .position(|a| a == "--duration")
                .and_then(|i| args.get(i + 1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(60);
            let out_path = args
                .iter()
                .position(|a| a == "--out")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "elevated-results.json".to_string());
            cmd_full_run(Duration::from_secs(duration_secs), &out_path);
        }
        other => eprintln!("unknown subcommand: {other} (expected snapshot|etw-attempt|full-run)"),
    }
}

#[derive(Serialize)]
struct ConnWithIdentity {
    #[serde(flatten)]
    conn: netsnapshot::TcpConn,
    image_path: Option<String>,
    start_time_filetime: Option<u64>,
    services: Vec<svc::ServiceHit>,
}

fn cmd_snapshot() {
    let tcp = netsnapshot::snapshot_tcp();
    let udp = netsnapshot::snapshot_udp();

    let enriched: Vec<ConnWithIdentity> = tcp
        .into_iter()
        .map(|c| {
            let identity = procinfo::identity_for_pid(c.pid);
            let services = svc::services_for_pid(c.pid);
            ConnWithIdentity {
                conn: c,
                image_path: identity.image_path,
                start_time_filetime: identity.start_time_filetime,
                services,
            }
        })
        .collect();

    let out = json!({
        "tcp": enriched,
        "udp": udp,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

fn cmd_etw_attempt() {
    let mut attempts = Vec::new();
    for i in 1..=2 {
        let result = etwnet::run_session(Duration::from_secs(3));
        let (ok, detail) = match &result {
            Ok(captured) => (
                true,
                format!(
                    "captured {} net events, {} dns events",
                    captured.net_events.lock().unwrap().len(),
                    captured.dns_events.lock().unwrap().len()
                ),
            ),
            Err(e) => (false, format!("{e:?}")),
        };
        attempts.push(json!({"attempt": i, "ok": ok, "detail": detail}));
    }
    println!("{}", serde_json::to_string_pretty(&json!({"attempts": attempts})).unwrap());
}

fn cmd_full_run(duration: Duration, out_path: &str) {
    eprintln!("[full-run] restart-loop check (2 consecutive sessions, 2s each)...");
    for i in 1..=2 {
        match etwnet::run_session(Duration::from_secs(2)) {
            Ok(_) => eprintln!("  attempt {i}: ok"),
            Err(e) => eprintln!("  attempt {i}: FAILED: {e:?}"),
        }
    }

    eprintln!("[full-run] starting {duration:?} measurement run with load generation...");

    let poll_duration = duration;
    let poll_handle = std::thread::spawn(move || {
        etwnet::SnapshotIndex::poll_during(poll_duration, Duration::from_millis(200))
    });

    let load_duration = duration;
    let load_handle = std::thread::spawn(move || {
        if loadgen::iperf3_available() {
            eprintln!("  [load] iperf3 found on PATH, using it");
            loadgen::run_iperf3(load_duration);
        } else {
            eprintln!("  [load] iperf3 not found, using built-in TCP loopback + curl.exe HTTPS download generators");
            let d2 = load_duration;
            let t1 = std::thread::spawn(move || loadgen::tcp_loopback_load(d2));
            loadgen::curl_download_loop(load_duration, "https://speed.cloudflare.com/__down?bytes=25000000");
            let _ = t1.join();
        }
    });

    let cpu_start = selfstats::sample();
    let session_result = etwnet::run_session(duration);
    let cpu_end = selfstats::sample();
    let cpu_pct = selfstats::cpu_percent(&cpu_start, &cpu_end);

    let _ = load_handle.join();
    let idx = poll_handle.join().unwrap_or_default();

    let stats = rawstats::query_session_stats(etwnet::TRACE_NAME);

    let (mismatch, net_event_count, dns_event_count, schema_errors, session_ok, session_err) =
        match &session_result {
            Ok(captured) => {
                let events = captured.net_events.lock().unwrap();
                let mismatch = etwnet::compute_mismatch(&events, &idx);
                (
                    Some(mismatch),
                    events.len(),
                    captured.dns_events.lock().unwrap().len(),
                    captured
                        .schema_errors
                        .load(std::sync::atomic::Ordering::Relaxed),
                    true,
                    None,
                )
            }
            Err(e) => (None, 0, 0, 0, false, Some(format!("{e:?}"))),
        };

    eprintln!("[full-run] QUIC/UDP-443 probe...");
    let quic_probe = quic_probe();

    eprintln!("[full-run] svchost service attribution sample...");
    let svchost_sample = svchost_attribution_sample();

    let mismatch_rates = mismatch.as_ref().map(|m| {
        json!({
            "tcp_send_rate": m.tcp_send_rate(),
            "tcp_recv_rate": m.tcp_recv_rate(),
            "udp_send_rate": m.udp_send_rate(),
            "udp_recv_rate": m.udp_recv_rate(),
        })
    });

    let out = json!({
        "session_ok": session_ok,
        "session_error": session_err,
        "duration_secs": duration.as_secs(),
        "net_event_count": net_event_count,
        "dns_event_count": dns_event_count,
        "schema_parse_errors": schema_errors,
        "mismatch": mismatch,
        "mismatch_rates": mismatch_rates,
        "session_stats": stats.as_ref().ok(),
        "session_stats_error": stats.as_ref().err(),
        "cpu_percent_overhead": cpu_pct,
        "quic_udp443_probe": quic_probe,
        "svchost_attribution_sample": svchost_sample,
    });

    let text = serde_json::to_string_pretty(&out).unwrap();
    if let Err(e) = std::fs::write(out_path, &text) {
        eprintln!("failed to write {out_path}: {e}");
    } else {
        eprintln!("[full-run] results written to {out_path}");
    }
    println!("{text}");
}

/// Sends a raw UDP datagram to port 443 of a known QUIC-capable endpoint
/// (Cloudflare, 1.1.1.1) to check whether UdpIp send events fire for
/// port-443 traffic even without a full QUIC handshake (the in-box
/// `curl.exe` has no HTTP/3 support - see loadgen.rs - so a real QUIC
/// handshake isn't exercised here; this only checks that ETW sees the UDP/443
/// send at all). Correlate the resulting event (if any) against this
/// process's own PID for a definitive send-side attribution check.
fn quic_probe() -> serde_json::Value {
    use std::net::UdpSocket;
    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(e) => return json!({"error": format!("bind failed: {e}")}),
    };
    let sent = socket.send_to(&[0u8; 32], "1.1.1.1:443").is_ok();
    json!({
        "attempted_udp_443_send": sent,
        "note": "in-box curl.exe has no HTTP/3/QUIC support (Schannel backend); this only probes raw UDP/443 send visibility, not a real QUIC handshake",
    })
}

fn svchost_attribution_sample() -> serde_json::Value {
    // Candidate PIDs come from both TCP and UDP tables (many svchost-hosted
    // services - mDNS, LLMNR, SSDP, DNS client cache - are UDP-only).
    let mut pids: Vec<u32> = netsnapshot::snapshot_tcp()
        .into_iter()
        .map(|c| c.pid)
        .chain(netsnapshot::snapshot_udp().into_iter().map(|c| c.pid))
        .collect();
    pids.retain(|&p| p != 0); // PID 0 is System Idle / a stopped-service sentinel, not a real process
    pids.sort_unstable();
    pids.dedup();

    let mut samples = Vec::new();
    for pid in pids {
        // `EnumServicesStatusExW` needs no per-process handle/privilege, so
        // this works even when `procinfo::identity_for_pid` can't open the
        // process (see results doc: non-elevated image-path resolution is a
        // separate, narrower privilege limitation than the ETW session one).
        let services = svc::services_for_pid(pid);
        if services.is_empty() {
            continue;
        }
        let identity = procinfo::identity_for_pid(pid);
        samples.push(json!({
            "pid": pid,
            "image_path": identity.image_path,
            "image_path_resolved": identity.image_path.is_some(),
            "hosted_services": services,
        }));
        if samples.len() >= 5 {
            break;
        }
    }
    json!(samples)
}
