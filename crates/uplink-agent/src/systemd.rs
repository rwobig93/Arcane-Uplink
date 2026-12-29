//! systemd daemon host (`Type=notify`): READY after the socket is bound,
//! watchdog pings when `WatchdogSec=` is set, STOPPING on SIGTERM or an
//! agent-requested stop. A restart request exits 75, which
//! `Restart=on-failure` turns into a restart.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sd_notify::NotifyState;
use uplink_core::build_identity::BuildIdentity;
use uplink_core::collector::PrivilegeMode;
use uplink_proto::agent::LogLevel;
use uplink_proto::transport::policy::AGENT_SERVICE_ACCOUNT;
use uplink_proto::transport::{PlatformTransport, TransportOptions};

use crate::alerts::secrets::default_secret_store;
use crate::authz::platform_authorizer;
use crate::cli::RunOptions;
use crate::host::AgentHost;
use crate::instance_lock::{InstanceLock, LockError};
use crate::logging::{self, LoggingConfig};
use crate::run::{endpoint, runtime, wait_for_stop};
use crate::runtime::{PillarFactories, Runtime, RuntimeConfig};
use crate::shutdown::{ShutdownSignal, StopReason};

fn notify(states: &[NotifyState<'_>]) {
    if let Err(err) = sd_notify::notify(states) {
        tracing::warn!(%err, "sd_notify failed");
    }
}

/// How often the start-up timeout is pushed out while the store opens.
const START_EXTEND_EVERY: Duration = Duration::from_secs(20);
/// How far each push moves the start-up timeout from now.
const START_EXTEND_BY: Duration = Duration::from_secs(60);

/// The `sd_notify` line that moves the start-up deadline `by` from now.
fn extend_timeout_message(by: Duration) -> String {
    format!("EXTEND_TIMEOUT_USEC={}", by.as_micros())
}

fn notify_extend_timeout(by: Duration) {
    notify(&[NotifyState::Custom(&extend_timeout_message(by))]);
}

/// Drives `work` while calling `extend(by)` at once and then every `every`,
/// so a long start (a store conversion) is not cut off by the unit's start
/// timeout. Stops extending when `work` ends.
async fn with_start_extension<T>(
    work: impl Future<Output = T>,
    every: Duration,
    by: Duration,
    mut extend: impl FnMut(Duration),
) -> T {
    tokio::pin!(work);
    let mut ticker = tokio::time::interval(every);
    loop {
        tokio::select! {
            output = &mut work => return output,
            _ = ticker.tick() => extend(by),
        }
    }
}

/// The single-instance lock of the service, beside its socket.
fn service_lock_path(identity: &BuildIdentity) -> PathBuf {
    Path::new(identity.socket_path).with_file_name("agent.lock")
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
    let lock_path = service_lock_path(BuildIdentity::current());
    let _instance_lock = match InstanceLock::acquire(&lock_path) {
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
            let config = RuntimeConfig::resolve_with_override(
                PrivilegeMode::Privileged,
                options.data_dir.clone(),
            )?;
            let secrets = default_secret_store()?;
            let opened = with_start_extension(
                Runtime::open(config, secrets),
                START_EXTEND_EVERY,
                START_EXTEND_BY,
                notify_extend_timeout,
            )
            .await?;
            opened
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installed_service_keeps_its_lock_file() {
        assert_eq!(
            service_lock_path(&BuildIdentity::INSTALLED),
            Path::new("/run/arcane-uplink/agent.lock")
        );
    }

    #[test]
    fn the_extension_message_carries_microseconds() {
        assert_eq!(
            extend_timeout_message(Duration::from_secs(60)),
            "EXTEND_TIMEOUT_USEC=60000000"
        );
    }

    #[tokio::test]
    async fn a_slow_start_is_extended_repeatedly_and_returns_its_output() {
        let mut pushes = Vec::new();
        let out = with_start_extension(
            async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                7
            },
            Duration::from_millis(20),
            Duration::from_secs(60),
            |by| pushes.push(by),
        )
        .await;
        assert_eq!(out, 7);
        assert!(pushes.len() >= 3, "{} pushes", pushes.len());
        assert!(pushes.iter().all(|by| *by == Duration::from_secs(60)));
    }
}
