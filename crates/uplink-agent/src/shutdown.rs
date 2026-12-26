//! Agent-initiated stops. Each host waits on a [`ShutdownSignal`] next to its
//! service-manager or console stop signals and turns the resulting
//! [`StopReason`] into its exit status.

use std::sync::Arc;

use tokio::sync::watch;

/// Exit status of a stop the agent asked for so that its service manager
/// starts it again (`EX_TEMPFAIL`). systemd's `Restart=on-failure` and the
/// Windows service recovery actions both treat a non-zero status as a
/// failure and restart the service.
pub const RESTART_EXIT_CODE: u8 = 75;

/// Exit status of a start that a restart cannot fix (`EX_CONFIG`), such as a
/// database written by a newer version. The systemd unit lists it in
/// `RestartPreventExitStatus=` so it does not restart in a loop.
pub const UNRECOVERABLE_EXIT_CODE: u8 = 78;

/// Exit status of a run that ended with `err`: [`UNRECOVERABLE_EXIT_CODE`]
/// when a restart cannot help, otherwise 1.
pub fn failure_exit_code(err: &anyhow::Error) -> u8 {
    let unrecoverable = err.chain().any(|cause| {
        cause
            .downcast_ref::<uplink_store::StoreError>()
            .is_some_and(uplink_store::StoreError::needs_user_action)
    });
    if unrecoverable {
        UNRECOVERABLE_EXIT_CODE
    } else {
        1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Ctrl+C, SIGTERM or a service-manager stop.
    Terminated,
    /// The agent asked to be started again.
    Restart,
}

impl StopReason {
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Terminated => 0,
            Self::Restart => RESTART_EXIT_CODE,
        }
    }
}

/// How a pillar asks its host for an orderly stop.
pub trait ShutdownControl: Send + Sync + 'static {
    fn request_stop(&self, reason: StopReason);
}

/// Shared between the host, which waits on it, and the pillars, which
/// request a stop through [`ShutdownControl`]. The first request wins.
#[derive(Debug, Clone)]
pub struct ShutdownSignal {
    tx: Arc<watch::Sender<Option<StopReason>>>,
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownSignal {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(None);
        Self { tx: Arc::new(tx) }
    }

    pub fn request(&self, reason: StopReason) {
        self.tx.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(reason);
            true
        });
    }

    pub fn requested(&self) -> Option<StopReason> {
        *self.tx.borrow()
    }

    /// Resolves once a stop has been requested, immediately if one already
    /// was.
    pub async fn wait(&self) -> StopReason {
        let mut rx = self.tx.subscribe();
        let requested = rx.wait_for(Option::is_some).await.map(|reason| *reason);
        match requested {
            Ok(reason) => reason.unwrap_or(StopReason::Terminated),
            // `self` owns the sender, so the channel cannot close while this
            // future is alive.
            Err(_) => std::future::pending().await,
        }
    }
}

impl ShutdownControl for ShutdownSignal {
    fn request_stop(&self, reason: StopReason) {
        self.request(reason);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_restart_exits_with_the_restart_status() {
        assert_eq!(StopReason::Restart.exit_code(), 75);
        assert_eq!(StopReason::Terminated.exit_code(), 0);
    }

    #[test]
    fn a_store_from_a_newer_version_exits_with_the_unrecoverable_status() {
        let too_new = anyhow::Error::new(uplink_store::StoreError::SchemaTooNew {
            found: 99,
            supported: 15,
        })
        .context("opening store at store.db");
        assert_eq!(failure_exit_code(&too_new), UNRECOVERABLE_EXIT_CODE);
        assert_eq!(UNRECOVERABLE_EXIT_CODE, 78);
        let other = anyhow::Error::new(uplink_store::StoreError::WriterClosed)
            .context("opening store at store.db");
        assert_eq!(failure_exit_code(&other), 1);
    }

    #[tokio::test]
    async fn the_first_request_wins_and_late_waiters_see_it() {
        let signal = ShutdownSignal::new();
        assert_eq!(signal.requested(), None);
        let waiter = tokio::spawn({
            let signal = signal.clone();
            async move { signal.wait().await }
        });

        signal.request_stop(StopReason::Restart);
        signal.request_stop(StopReason::Terminated);

        let reason = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("the waiter wakes")
            .expect("the waiter does not panic");
        assert_eq!(reason, StopReason::Restart);
        assert_eq!(signal.requested(), Some(StopReason::Restart));
        assert_eq!(signal.wait().await, StopReason::Restart);
    }
}
