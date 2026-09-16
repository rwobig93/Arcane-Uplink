//! Entry points for each CLI command.

use std::sync::Arc;

use anyhow::Context;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::LogLevel;
use uplink_proto::transport::{Endpoint, PlatformTransport, TransportOptions};

use crate::alerts::secrets::default_secret_store;
use crate::authz::platform_authorizer;
use crate::cli::RunOptions;
use crate::host::AgentHost;
use crate::logging::{self, LoggingConfig};
use crate::runtime::{PillarFactories, Runtime, RuntimeConfig};

pub fn endpoint(options: &RunOptions) -> Endpoint {
    options
        .endpoint
        .clone()
        .map(Endpoint::new)
        .unwrap_or_else(Endpoint::platform_default)
}

pub fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("uplink-agent")
        .build()
        .context("building tokio runtime")
}

/// Foreground development mode: stdout + per-user log files, no service
/// manager, stops on Ctrl+C (and SIGTERM on Unix).
pub fn console(options: RunOptions) -> anyhow::Result<()> {
    let log_dir = options
        .log_dir
        .clone()
        .or_else(logging::console_log_dir)
        .filter(|dir| {
            std::fs::create_dir_all(dir)
                .inspect_err(|err| {
                    eprintln!(
                        "uplink-agent: not writing log files to {}: {err}",
                        dir.display()
                    )
                })
                .is_ok()
        });
    let (_guard, log_control) = logging::init(&LoggingConfig {
        stdout: true,
        log_dir,
        level: options.log_level.unwrap_or(LogLevel::Info),
    })?;

    runtime()?.block_on(async {
        let endpoint = endpoint(&options);
        let transport = PlatformTransport::new(TransportOptions {
            unix_socket_group: options.socket_group.clone(),
            ..TransportOptions::default()
        });
        let agent_runtime = Runtime::open(
            RuntimeConfig::resolve_with_override(
                PrivilegeMode::Degraded,
                options.data_dir.clone(),
            )?,
            default_secret_store()?,
        )
        .await?;
        let builder = AgentHost::builder()
            .authorizer(platform_authorizer(options.socket_group.as_deref()))
            .log_control(Arc::clone(&log_control));
        let running = agent_runtime
            .start(builder, PillarFactories::platform(), &transport, &endpoint)
            .await?;
        tracing::info!(%endpoint, "agent running in console mode; press Ctrl+C to stop");
        wait_for_termination().await?;
        running.shutdown().await
    })
}

#[cfg(unix)]
pub(crate) async fn wait_for_termination() -> anyhow::Result<()> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = terminate.recv() => {}
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) async fn wait_for_termination() -> anyhow::Result<()> {
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Service-manager mode.
pub fn service(options: RunOptions) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        crate::service_windows::run(options)
    }
    #[cfg(target_os = "linux")]
    {
        crate::systemd::run(options)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = options;
        anyhow::bail!("service mode is only supported on Windows and Linux")
    }
}

pub fn install(start: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        crate::service_windows::install(start)
    }
    #[cfg(not(windows))]
    {
        let _ = start;
        anyhow::bail!("`install` is Windows-only; on Linux install the packaged systemd unit (see crates/uplink-agent/dist/linux)")
    }
}

pub fn uninstall() -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        crate::service_windows::uninstall()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("`uninstall` is Windows-only; on Linux remove the packaged systemd unit")
    }
}
