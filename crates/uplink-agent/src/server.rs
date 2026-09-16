//! Accept loop: one task per connection, bounded retry on accept errors,
//! graceful shutdown.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use uplink_proto::transport::Listener;

use crate::dispatch::Dispatcher;
use crate::session::{serve_connection, SessionConfig};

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
        let mut consecutive_errors: u32 = 0;
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                accepted = listener.accept() => match accepted {
                    Ok(connection) => {
                        consecutive_errors = 0;
                        connections.spawn(serve_connection(
                            connection,
                            Arc::clone(&self.dispatcher),
                            Arc::clone(&self.config),
                        ));
                    }
                    Err(err) => {
                        consecutive_errors = consecutive_errors.saturating_add(1);
                        tracing::warn!(%err, consecutive_errors, "ipc accept failed");
                        let delay = Duration::from_millis(50 * u64::from(consecutive_errors.min(40)));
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
