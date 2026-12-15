//! `uplink-agent-fatal.log`: a fixed-name file written directly, independent
//! of the `tracing` file appender, so a startup failure or panic is recorded
//! even when the appender is already torn down or never flushes.

use std::io::Write as _;
use std::path::Path;

/// Size at which the fatal log is restarted.
const MAX_FATAL_LOG_BYTES: u64 = 256 * 1024;

pub const FILE_NAME: &str = "uplink-agent-fatal.log";

/// Appends one timestamped entry to the fatal log in `dir`.
pub fn append(dir: &Path, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let path = dir.join(FILE_NAME);
    // A service that fails on every restart would otherwise grow this file
    // without bound; start over once it passes the cap.
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_FATAL_LOG_BYTES) {
        let _ = std::fs::remove_file(&path);
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "[{}] {text}", now.as_secs())
}
