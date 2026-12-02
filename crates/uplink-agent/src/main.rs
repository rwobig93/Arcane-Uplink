//! Privileged agent binary. See `uplink-agent help` and the library docs.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use uplink_agent::cli::{self, CliCommand, USAGE};
use uplink_agent::logging;
use uplink_agent::run;

fn main() -> ExitCode {
    if let Err(error) = uplink_core::dll_search::harden() {
        eprintln!("uplink-agent: DLL search-order hardening failed: {error}");
    }
    let command = match cli::parse(std::env::args().skip(1)) {
        Ok(command) => command,
        Err(err) => {
            eprintln!("uplink-agent: {err}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // The elevated consent helper (item 19-8) reports through its exit code
    // rather than through `anyhow`, because the app has to tell "the agent
    // refused the command" from "the request was refused" from "the agent was
    // unreachable" and act differently on each. Handled before the shared
    // Ok/Err mapping below, which only has two outcomes.
    if let CliCommand::ElevatedConsent { request, digest } = &command {
        return ExitCode::from(uplink_agent::consent::helper::run_main(request, digest));
    }
    // Resolved before `command` is moved into `run::console`/`run::service`
    // below, using the exact same override-or-default precedence they use
    // internally, so a startup failure can still be logged to the directory
    // that run would have used.
    let log_dir = fatal_log_dir(&command);
    let result = match command {
        CliCommand::Console(options) => run::console(options),
        CliCommand::Service(options) => run::service(options),
        CliCommand::Install { start } => run::install(start),
        CliCommand::Uninstall => run::uninstall(),
        CliCommand::UpdateHelper => update_helper(),
        // Returned above, before the log directory is resolved.
        CliCommand::ElevatedConsent { .. } => unreachable!("handled above"),
        CliCommand::Help => {
            println!("{USAGE}");
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let message = format!("{err:#}");
            // eprintln! alone vanishes when the process is started hidden
            // with stderr discarded (exactly how the perf harness starts
            // it). `tracing::error!` here would not help: the subscriber
            // `run::console`/`run::service` installs owns a `LoggingGuard`
            // that is a *local* of that function, so it is already dropped
            // (and its file-writer thread already shut down) by the time
            // control returns to this `Err` arm - writing directly into the
            // log directory the run attempted to use is what actually lands
            // a fatal startup error (e.g. a failed IPC bind) in the log.
            if let Some(dir) = &log_dir {
                let _ = write_fatal_log(dir, &message);
            }
            eprintln!("uplink-agent: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Same log-directory resolution `run::console`/`run::service` use
/// internally (`--log-dir` override, else the per-OS default) - `None` only
/// when console mode has no writable default either, matching their
/// stdout-only fallback.
fn fatal_log_dir(command: &CliCommand) -> Option<PathBuf> {
    match command {
        CliCommand::Console(options) => options.log_dir.clone().or_else(logging::console_log_dir),
        CliCommand::Service(options) => Some(
            options
                .log_dir
                .clone()
                .unwrap_or_else(logging::service_log_dir),
        ),
        // The helpers log to the journal (stdout) only, or - for
        // `elevated-consent` - to their own audit file (`consent::audit`).
        CliCommand::Install { .. }
        | CliCommand::Uninstall
        | CliCommand::UpdateHelper
        | CliCommand::ElevatedConsent { .. }
        | CliCommand::Help => None,
    }
}

/// Root update helper (item 12-4), run by `arcane-uplink-update.service`.
#[cfg(target_os = "linux")]
fn update_helper() -> anyhow::Result<()> {
    uplink_agent::updates::install_linux::run_helper_main()
}

#[cfg(not(target_os = "linux"))]
fn update_helper() -> anyhow::Result<()> {
    anyhow::bail!("update-helper is only available on Linux")
}

/// Appends one line to a fixed-name file in `dir`, independent of the
/// (already torn down) `tracing` file appender, so it survives regardless.
fn write_fatal_log(dir: &Path, message: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("uplink-agent-fatal.log"))?;
    writeln!(
        file,
        "[{}] uplink-agent failed to start: {message}",
        now.as_secs()
    )
}
