//! systemd daemon host (`Type=notify`): READY after the socket is bound,
//! watchdog pings when `WatchdogSec=` is set, STOPPING on SIGTERM or an
//! agent-requested stop. A restart request exits 75, which
//! `Restart=on-failure` turns into a restart.

use std::path::Path;
use std::sync::Arc;

use sd_notify::NotifyState;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::LogLevel;
use uplink_proto::transport::policy::AGENT_SERVICE_ACCOUNT;
use uplink_proto::transport::{PlatformTransport, TransportOptions};

use crate::alerts::secrets::default_secret_store;
use crate::authz::platform_authorizer;
use crate::cli::RunOptions;
use crate::host::AgentHost;
use crate::instance_lock::{InstanceLock, LockError, SERVICE_LOCK_PATH};
use crate::logging::{self, LoggingConfig};
use crate::run::{endpoint, runtime, wait_for_stop};
use crate::runtime::{PillarFactories, Runtime, RuntimeConfig};
use crate::shutdown::{ShutdownSignal, StopReason};

fn notify(states: &[NotifyState<'_>]) {
    if let Err(err) = sd_notify::notify(states) {
        tracing::warn!(%err, "sd_notify failed");
    }
}

pub fn run(options: RunOptions) -> anyhow::Result<StopReason> {
    let log_dir = options
        .log_dir
        .clone()
        .unwrap_or_else(logging::service_log_dir);
    // stdout goes to the journal; files give rotation/retention independent
    // of journald configuration.
    let (_guard, log_control) = logging::init(&LoggingConfig {
        stdout: true,
        log_dir: Some(log_dir),
        level: options.log_level.unwrap_or(LogLevel::Info),
    })?;

    // A missing run directory (unit without RuntimeDirectory=) only disables
    // the guard; a held lock means a second service agent and is fatal.
    let _instance_lock = match InstanceLock::acquire(Path::new(SERVICE_LOCK_PATH)) {
        Ok(lock) => Some(lock),
        Err(err @ LockError::Held(_)) => {
            tracing::error!("{err}; exiting");
            return Err(err.into());
        }
        Err(err) => {
            tracing::warn!("{err}; running without the single-instance lock");
            None
        }
    };

    runtime()?.block_on(async {
        let socket_group = options
            .socket_group
            .clone()
            .unwrap_or_else(|| AGENT_SERVICE_ACCOUNT.to_string());
        let endpoint = endpoint(&options);
        let transport = PlatformTransport::new(TransportOptions {
            unix_socket_group: Some(socket_group.clone()),
            ..TransportOptions::default()
        });
        let stop = ShutdownSignal::new();
        let builder = AgentHost::builder()
            .authorizer(platform_authorizer(Some(&socket_group)))
            .log_control(Arc::clone(&log_control))
            .shutdown(Arc::new(stop.clone()));
        let started = async {
            Runtime::open(
                RuntimeConfig::resolve_with_override(
                    PrivilegeMode::Privileged,
                    options.data_dir.clone(),
                )?,
                default_secret_store()?,
            )
            .await?
            .start(builder, PillarFactories::platform(), &transport, &endpoint)
            .await
        };
        let running = match started.await {
            Ok(running) => running,
            Err(err) => {
                notify(&[NotifyState::Status(&format!("failed to start: {err:#}"))]);
                return Err(err);
            }
        };
        notify(&[NotifyState::Ready, NotifyState::Status("serving ipc")]);

        let watchdog = sd_notify::watchdog_enabled().map(|timeout| {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(timeout / 2);
                loop {
                    ticker.tick().await;
                    notify(&[NotifyState::Watchdog]);
                }
            })
        });

        let reason = wait_for_stop(&stop).await?;
        let status = match reason {
            StopReason::Terminated => "stopping",
            StopReason::Restart => "restarting",
        };
        notify(&[NotifyState::Stopping, NotifyState::Status(status)]);
        if let Some(watchdog) = watchdog {
            watchdog.abort();
        }
        running.shutdown_for(reason).await?;
        Ok(reason)
    })
}
