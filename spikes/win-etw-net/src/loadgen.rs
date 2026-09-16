//! Traffic generators used only by `full-run` (elevated) so the ETW session
//! has something to observe: since no `iperf3` is installed on this dev
//! machine (checked via `where iperf3`, not found), this uses `iperf3` if
//! present on the PATH at runtime, and otherwise falls back to (a) a
//! built-in local TCP loopback generator and (b) repeated external HTTPS
//! downloads via the `curl.exe` that ships with Windows, run concurrently
//! for the requested duration.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::time::{Duration, Instant};

pub fn iperf3_available() -> bool {
    Command::new("where")
        .arg("iperf3")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Runs `iperf3 -s` and `iperf3 -c 127.0.0.1` for `duration`. Only called if
/// [`iperf3_available`] returned true.
pub fn run_iperf3(duration: Duration) {
    let secs = duration.as_secs().max(1).to_string();
    let mut server = match Command::new("iperf3").args(["-s", "-1"]).spawn() {
        Ok(c) => c,
        Err(_) => return,
    };
    std::thread::sleep(Duration::from_millis(500));
    let _ = Command::new("iperf3")
        .args(["-c", "127.0.0.1", "-t", &secs])
        .output();
    let _ = server.wait();
}

/// Built-in fallback load generator #1: saturate a local TCP loopback
/// connection with a server + client thread pair for `duration`.
pub fn tcp_loopback_load(duration: Duration) {
    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(_) => return,
    };
    let addr = listener.local_addr().unwrap();

    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 64 * 1024];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        }
    });

    if let Ok(mut stream) = TcpStream::connect(addr) {
        let chunk = vec![0xABu8; 64 * 1024];
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            if stream.write_all(&chunk).is_err() {
                break;
            }
        }
    }

    let _ = server.join();
}

/// Built-in fallback load generator #2: repeated external HTTPS downloads via
/// the in-box `curl.exe`, for `duration`. Also serves as part of the
/// QUIC/UDP-443 investigation (see `main.rs` for the dedicated UDP/443 probe;
/// this in-box curl.exe build has no HTTP/3 support, confirmed via
/// `curl.exe --version` -> Schannel backend, no `HTTP3` in the protocol
/// list, so this generator only exercises TCP/443, not QUIC).
pub fn curl_download_loop(duration: Duration, url: &str) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        let _ = Command::new("curl.exe")
            .args(["-s", "-o", "NUL", "--max-time", "10", url])
            .output();
    }
}
