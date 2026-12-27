//! Entry points for each CLI command.

use std::sync::Arc;

use anyhow::Context;
use uplink_core::build_identity::BuildIdentity;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::LogLevel;
use uplink_proto::transport::{Endpoint, PlatformTransport, TransportOptions};

use crate::alerts::secrets::default_secret_store;
use crate::authz::platform_authorizer;
use crate::cli::RunOptions;
use crate::elevation;
use crate::host::AgentHost;
use crate::logging::{self, LoggingConfig};
use crate::runtime::{PillarFactories, Runtime, RuntimeConfig};
use crate::shutdown::{ShutdownSignal, StopReason};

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
        .thread_name("uplink-agent-rt")
        .build()
        .context("building tokio runtime")
}

/// Foreground development mode: stdout + per-user log files, no service
/// manager, stops on Ctrl+C (and SIGTERM on Unix) or when the agent asks to
/// restart, which exits with [`StopReason::exit_code`] and is not restarted.
///
/// `--privileged` requests `PrivilegeMode::Privileged` instead
/// of the default `Degraded`, so ETW network attribution, raw-socket
/// reachability probing and Linux SMART are attempted from a developer
/// console rather than only from an installed service. The request is
/// refused - never silently downgraded - unless the process is genuinely
/// elevated; see `elevation::require_privileged_elevation`. Because
/// `RuntimeConfig::resolve_with_override` gives `Privileged` the same
/// machine-wide data root a service uses, a privileged console run shares
/// that root with an installed service. A release build also shares the default
/// pipe name, so the pipe bind's `FILE_FLAG_FIRST_PIPE_INSTANCE` check
/// (`uplink_proto::transport`) makes the second process to start fail loudly; a
/// development build has its own pipe and is stopped by
/// `elevation::require_unused_data_root` instead.
pub fn console(options: RunOptions) -> anyhow::Result<StopReason> {
    let privilege_mode = if options.privileged {
        elevation::require_privileged_elevation(elevation::is_process_elevated)?;
        elevation::require_unused_data_root(
            BuildIdentity::current(),
            options.data_dir.is_some(),
            elevation::installed_agent_is_serving,
        )?;
        PrivilegeMode::Privileged
    } else {
        PrivilegeMode::Degraded
    };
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
    if privilege_mode == PrivilegeMode::Privileged {
        tracing::warn!(
            "console mode running PRIVILEGED (--privileged, elevated process confirmed) - \
             this is a developer console, not the installed service, but without --data-dir it \
             uses the same machine-wide data root; do not run alongside an installed service \
             instance"
        );
    }

    runtime()?.block_on(async {
        let endpoint = endpoint(&options);
        let transport = PlatformTransport::new(TransportOptions {
            unix_socket_group: options.socket_group.clone(),
            ..TransportOptions::default()
        });
        let (config, factories) = pillar_setup(
            &options,
            RuntimeConfig::resolve_with_override(privilege_mode, options.data_dir.clone())?,
        )?;
        let agent_runtime = Runtime::open(config, default_secret_store()?).await?;
        let stop = ShutdownSignal::new();
        let builder = AgentHost::builder()
            .authorizer(platform_authorizer(options.socket_group.as_deref()))
            .log_control(Arc::clone(&log_control))
            .shutdown(Arc::new(stop.clone()));
        let running = agent_runtime
            .start(builder, factories, &transport, &endpoint)
            .await?;
        #[cfg(feature = "demo-data")]
        if options.demo {
            let sink = running.event_sink();
            for draft in
                crate::runtime::demo::DemoSeed::event_drafts(uplink_core::time::now_unix_ms())
            {
                sink.emit(draft);
            }
        }
        tracing::info!(%endpoint, "agent running in console mode; press Ctrl+C to stop");
        let reason = wait_for_stop(&stop).await?;
        running.shutdown_for(reason).await?;
        Ok(reason)
    })
}

/// The runtime config and pillars for `options`: the host's collectors, or
/// with `--demo` the fictional data set in a data directory it has claimed.
#[cfg(feature = "demo-data")]
fn pillar_setup(
    options: &RunOptions,
    config: RuntimeConfig,
) -> anyhow::Result<(RuntimeConfig, PillarFactories)> {
    use crate::runtime::demo::{DemoClock, DemoMode, DemoVariant};
    if !options.demo {
        return Ok((config, PillarFactories::platform()));
    }
    let dir = options
        .data_dir
        .as_deref()
        .context("--demo requires --data-dir")?;
    DemoMode::claim_data_dir(dir)?;
    let variant = DemoVariant::from_env()?;
    Ok((
        config.with_demo(),
        DemoMode::factories_for(DemoClock::system(), variant),
    ))
}

#[cfg(not(feature = "demo-data"))]
fn pillar_setup(
    options: &RunOptions,
    config: RuntimeConfig,
) -> anyhow::Result<(RuntimeConfig, PillarFactories)> {
    anyhow::ensure!(
        !options.demo,
        "this build has no demo data; rebuild with the demo-data feature"
    );
    Ok((config, PillarFactories::platform()))
}

/// Waits for an OS termination signal or an agent-requested stop.
pub(crate) async fn wait_for_stop(stop: &ShutdownSignal) -> anyhow::Result<StopReason> {
    tokio::select! {
        result = wait_for_termination() => result.map(|()| StopReason::Terminated),
        reason = stop.wait() => {
            tracing::info!(?reason, "agent stop requested");
            Ok(reason)
        }
    }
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

/// Service-manager mode. On Windows the stop reason reaches the SCM as the
/// reported service exit code, so the process itself exits 0.
pub fn service(options: RunOptions) -> anyhow::Result<StopReason> {
    #[cfg(windows)]
    {
        crate::service_windows::run(options).map(|()| StopReason::Terminated)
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
        anyhow::bail!(
            "`install` is Windows-only; on Linux install the packaged systemd unit (see crates/uplink-agent/dist/linux)"
        )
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
