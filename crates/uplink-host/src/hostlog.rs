//! Bounded lifecycle log for the UI host process.
//!
//! The host had no logging at all: `main.rs` sets
//! `windows_subsystem = "windows"`, so a release build has no console and
//! every `eprintln!` in this crate goes nowhere. An intermittent
//! "`uplink-ui.exe` quit itself with exit code 0" defect therefore took
//! three investigations to pin down, because nothing recorded *which*
//! shutdown path fired.
//!
//! This is the UI's counterpart to the agent's `uplink-agent-fatal.log`
//! (`crates/uplink-agent/src/main.rs` `write_fatal_log`) and uses the same
//! conventions: the agent's per-user log directory
//! ([`HostLog::directory`], matching `uplink_agent::logging::console_log_dir`),
//! a fixed file name, and plain appended lines written directly - no
//! `tracing` subscriber, no background writer thread.
//!
//! **Scope rules.** This app is performance-sensitive (see
//! `docs/performance/`), so the log is deliberately lifecycle-only:
//!
//! - Logged: process start, window create/close-requested/destroyed, every
//!   close-to-tray decision, every path that can end the process.
//! - Never logged: anything per-frame, per-feed-tick, per-geometry-event or
//!   otherwise proportional to running time. The measured idle path emits
//!   **zero** lines, so an idle app does no log I/O at all.
//!
//! Each record is one `write_all` of one already-formatted line under a
//! short mutex, with no buffering, so a hard kill cannot lose the last line
//! it managed to write. The file is capped at [`MAX_BYTES`] and rolled once
//! to `uplink-ui.log.1`, so it can never grow without bound.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use uplink_core::build_identity::BuildIdentity;

/// Current log file name inside [`HostLog::directory`].
pub const FILE_NAME: &str = "uplink-ui.log";
/// Previous generation, kept when the current file reaches [`MAX_BYTES`].
pub const ROLLED_FILE_NAME: &str = "uplink-ui.log.1";
/// Roll threshold. Lifecycle-only records make this thousands of launches.
pub const MAX_BYTES: u64 = 1024 * 1024;

static LOG: OnceLock<HostLog> = OnceLock::new();

/// Records one line per lifecycle event. Install once with
/// [`HostLog::install`]; write with the [`host_log!`] macro.
pub struct HostLog {
    /// `None` when no log directory could be resolved or the file could not
    /// be opened - every record then costs one atomic load and a mutex.
    sink: Mutex<Option<Sink>>,
}

impl HostLog {
    /// Opens the log and records the process start line. Idempotent: a
    /// second call is a no-op, so tests and re-entrant callers are safe.
    /// Never fails - a host that cannot log still runs.
    pub fn install(context: &str) {
        let first = LOG.get().is_none();
        let log = LOG.get_or_init(|| HostLog {
            sink: Mutex::new(Self::directory().and_then(|dir| Sink::open(dir).ok())),
        });
        if first {
            log.write(format_args!(
                "host: uplink-ui {} starting (pid {}, {context})",
                env!("CARGO_PKG_VERSION"),
                std::process::id()
            ));
            Self::install_panic_hook(log);
        }
    }

    /// Records every panic (thread, message, location, backtrace) before the
    /// previous hook runs. Release builds use `panic = "abort"`, so a panic on
    /// any thread ends the process right after the hook returns and this line
    /// is the only trace of it in the log file. It also gives back the screen
    /// strip any docked widget reserved.
    fn install_panic_hook(log: &'static HostLog) {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string payload");
            let location = info
                .location()
                .map_or_else(|| "unknown location".to_owned(), ToString::to_string);
            let backtrace = std::backtrace::Backtrace::force_capture();
            log.write(format_args!(
                "host: PANIC on thread '{}': {message} at {location}\n{backtrace}",
                thread.name().unwrap_or("<unnamed>")
            ));
            // Under `panic = "abort"` no exit path runs, so a docked widget's reserved strip
            // is given back here.
            crate::widgets::desktop::release_dock_reservations();
            previous(info);
        }));
    }

    /// Where the log lives: the same per-user directory the agent's
    /// console-mode log uses, so both halves of the app land together.
    /// `None` when the platform's base directory variable is unset.
    pub fn directory() -> Option<PathBuf> {
        let identity = BuildIdentity::current();
        if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA").map(|base| {
                PathBuf::from(base)
                    .join(identity.windows_log_folder)
                    .join("logs")
            })
        } else {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|home| PathBuf::from(home).join(".local").join("state"))
                })
                .map(|base| base.join(identity.linux_log_folder).join("logs"))
        }
    }

    /// Appends one line. A no-op before [`HostLog::install`] (one atomic
    /// load), so unit tests of instrumented code need no setup.
    pub fn record(args: std::fmt::Arguments<'_>) {
        if let Some(log) = LOG.get() {
            log.write(args);
        }
    }

    fn write(&self, args: std::fmt::Arguments<'_>) {
        let Ok(mut sink) = self.sink.lock() else {
            return;
        };
        if let Some(sink) = sink.as_mut() {
            sink.write_line(&format!("{} {args}\n", Timestamp::now()));
        }
    }
}

/// One line per lifecycle event. See the module doc for what may and may
/// not be logged - never call this from a per-frame or per-tick path.
macro_rules! host_log {
    ($($arg:tt)*) => {
        $crate::hostlog::HostLog::record(std::format_args!($($arg)*))
    };
}
pub(crate) use host_log;

/// RFC 3339 UTC instant, matching the agent's log timestamps.
struct Timestamp;

impl Timestamp {
    fn now() -> String {
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_else(|_| "0000-00-00T00:00:00Z".to_string())
    }
}

/// The open log file plus the byte count used to decide when to roll, so a
/// record never costs a `metadata()` syscall.
struct Sink {
    dir: PathBuf,
    /// `None` only between dropping the old handle and opening the new one
    /// inside [`Sink::roll`] - Windows refuses to rename a file this
    /// process still holds open without `FILE_SHARE_DELETE`.
    file: Option<File>,
    written: u64,
}

impl Sink {
    fn open(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let file = Self::append_to(&dir)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir,
            file: Some(file),
            written,
        })
    }

    fn append_to(dir: &Path) -> std::io::Result<File> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(FILE_NAME))
    }

    fn write_line(&mut self, line: &str) {
        if self.written >= MAX_BYTES {
            self.roll();
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        if file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }

    fn roll(&mut self) {
        // Drop the handle first: see the `file` field's doc comment.
        self.file = None;
        let _ = std::fs::remove_file(self.dir.join(ROLLED_FILE_NAME));
        let _ = std::fs::rename(self.dir.join(FILE_NAME), self.dir.join(ROLLED_FILE_NAME));
        self.file = Self::append_to(&self.dir).ok();
        self.written = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch/uplink-ui-hostlog")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn records_are_appended_as_whole_lines() {
        let dir = scratch("append");
        let mut sink = Sink::open(dir.clone()).expect("open sink");
        sink.write_line("first\n");
        sink.write_line("second\n");
        let contents = std::fs::read_to_string(dir.join(FILE_NAME)).expect("read log");
        assert_eq!(contents, "first\nsecond\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_log_rolls_once_instead_of_growing_without_bound() {
        let dir = scratch("roll");
        let mut sink = Sink::open(dir.clone()).expect("open sink");
        sink.write_line("old\n");
        sink.written = MAX_BYTES;
        sink.write_line("new\n");
        assert_eq!(
            std::fs::read_to_string(dir.join(ROLLED_FILE_NAME)).expect("read rolled log"),
            "old\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(FILE_NAME)).expect("read log"),
            "new\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_panic_on_a_worker_thread_is_written_to_the_log() {
        let dir = scratch("panic");
        let log: &'static HostLog = Box::leak(Box::new(HostLog {
            sink: Mutex::new(Some(Sink::open(dir.clone()).expect("open sink"))),
        }));
        HostLog::install_panic_hook(log);
        let joined = std::thread::Builder::new()
            .name("crash-probe".to_owned())
            .spawn(|| panic!("worker went down"))
            .expect("spawn")
            .join();
        assert!(joined.is_err());
        let contents = std::fs::read_to_string(dir.join(FILE_NAME)).expect("read log");
        assert!(contents.contains("PANIC on thread 'crash-probe': worker went down"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recording_before_install_is_a_no_op() {
        // `LOG` may already be installed by another test in this binary;
        // either way this must not panic.
        HostLog::record(format_args!("ignored"));
    }
}
