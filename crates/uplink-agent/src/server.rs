//! Accept loop: one task per connection, bounded retry on accept errors,
//! graceful shutdown.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use uplink_proto::transport::Listener;

use crate::dispatch::Dispatcher;
use crate::session::{serve_connection, SessionConfig};

/// Delay after a failed accept: grows with each failure in a row, up to 2 s.
#[derive(Debug, Default)]
pub(crate) struct AcceptBackoff {
    failures: u32,
}

impl AcceptBackoff {
    pub(crate) fn next_delay(&mut self) -> Duration {
        self.failures = self.failures.saturating_add(1);
        Duration::from_millis(50 * u64::from(self.failures.min(40)))
    }

    pub(crate) fn failures(&self) -> u32 {
        self.failures
    }

    pub(crate) fn reset(&mut self) {
        self.failures = 0;
    }
}

pub struct AgentServer {
    dispatcher: Arc<Dispatcher>,
    config: Arc<SessionConfig>,
}

impl AgentServer {
    pub fn new(dispatcher: Dispatcher, config: SessionConfig) -> Self {
        Self {
            dispatcher: Arc::new(dispatcher),
            config: Arc::new(config),
        }
    }

    pub fn dispatcher(&self) -> &Arc<Dispatcher> {
        &self.dispatcher
    }

    /// Serves `listener` until `shutdown` resolves, then aborts every open
    /// connection.
    pub async fn serve<L: Listener>(&self, mut listener: L, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        let mut connections = JoinSet::new();
        let mut backoff = AcceptBackoff::default();
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                accepted = listener.accept() => match accepted {
                    Ok(connection) => {
                        backoff.reset();
                        connections.spawn(serve_connection(
                            connection,
                            Arc::clone(&self.dispatcher),
                            Arc::clone(&self.config),
                        ));
                    }
                    Err(err) => {
                        let delay = backoff.next_delay();
                        tracing::warn!(%err, consecutive_errors = backoff.failures(), "ipc accept failed");
                        tokio::time::sleep(delay).await;
                    }
                },
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        }
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    }
}
