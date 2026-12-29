//! Structured logging: `tracing` to stdout (console mode) and/or a daily
//! rotated file (`tracing-appender`), with a runtime-reloadable level.
//!
//! Log locations:
//! - Windows service: `%ProgramData%\ArcaneUplink\logs` (created with a
//!   protected SYSTEM/Administrators-only-write DACL, see
//!   [`crate::secure_dir`]).
//! - Linux daemon: `/var/log/arcane-uplink` (systemd `LogsDirectory=`).
//! - Console/dev mode: stdout plus `%LOCALAPPDATA%\ArcaneUplink\logs` or
//!   `$XDG_STATE_HOME/arcane-uplink/logs` (fallback `~/.local/state/...`).
//!
//! Development builds use the folders of their own
//! [`BuildIdentity`](uplink_core::build_identity::BuildIdentity) instead.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, reload, Registry};
use uplink_core::build_identity::BuildIdentity;
use uplink_proto::agent::LogLevel;

use crate::agent_pillar::LogControl;

pub const LOG_FILE_PREFIX: &str = "uplink-agent";
pub const MAX_LOG_FILES: usize = 14;

#[derive(Debug, Clone)]
pub struct LoggingConfig {
    pub stdout: bool,
    pub log_dir: Option<PathBuf>,
    pub level: LogLevel,
}

pub fn level_filter(level: LogLevel) -> LevelFilter {
    match level {
        LogLevel::Error => LevelFilter::ERROR,
        LogLevel::Warn => LevelFilter::WARN,
        LogLevel::Info => LevelFilter::INFO,
        LogLevel::Debug => LevelFilter::DEBUG,
        LogLevel::Trace => LevelFilter::TRACE,
    }
}

/// Keeps the non-blocking file writer flushing; drop on shutdown.
pub struct LoggingGuard {
    _file: Option<WorkerGuard>,
}

struct ReloadLogControl {
    handle: reload::Handle<LevelFilter, Registry>,
}

impl LogControl for ReloadLogControl {
    fn set_level(&self, level: LogLevel) -> Result<(), String> {
        self.handle
            .reload(level_filter(level))
            .map_err(|err| format!("failed to change log level: {err}"))
    }
}

/// Installs the global subscriber.
pub fn init(config: &LoggingConfig) -> anyhow::Result<(LoggingGuard, Arc<dyn LogControl>)> {
    let (filter, handle) = reload::Layer::new(level_filter(config.level));
    let stdout_layer = config.stdout.then(|| fmt::layer().with_target(true));

    let (file_layer, file_guard) = match &config.log_dir {
        Some(dir) => {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("creating log directory {}", dir.display()))?;
            let appender = RollingFileAppender::builder()
                .rotation(Rotation::DAILY)
                .filename_prefix(LOG_FILE_PREFIX)
                .filename_suffix("log")
                .max_log_files(MAX_LOG_FILES)
                .build(dir)
                .with_context(|| format!("opening log files in {}", dir.display()))?;
            let (writer, guard) = tracing_appender::non_blocking(appender);
            (
                Some(fmt::layer().with_ansi(false).with_writer(writer)),
                Some(guard),
            )
        }
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(stdout_layer)
        .with(file_layer)
        .try_init()
        .context("installing tracing subscriber")?;

    Ok((
        LoggingGuard { _file: file_guard },
        Arc::new(ReloadLogControl { handle }),
    ))
}

/// Log directory for the privileged service/daemon.
pub fn service_log_dir() -> PathBuf {
    let identity = BuildIdentity::current();
    if cfg!(windows) {
        let program_data =
            std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
        PathBuf::from(program_data)
            .join(identity.data_folder)
            .join("logs")
    } else {
        PathBuf::from("/var/log").join(identity.linux_log_folder)
    }
}

/// Per-user log directory for console/dev mode, if one can be determined.
pub fn console_log_dir() -> Option<PathBuf> {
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
