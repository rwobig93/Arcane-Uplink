//! [`HttpClients`]: builds every outbound HTTPS client on first use.
//!
//! `reqwest`'s rustls backend reads the operating system's certificate store
//! while a client is built, and fails when there is none (minimal Linux
//! images without `ca-certificates`). Building at startup would make that
//! fatal for the whole agent, so nothing TLS-related is built until a feature
//! needs it: the updater and the HTTP alert channels then report the problem
//! while every other pillar keeps running.

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use uplink_core::collector::{Collector, CollectorError, CollectorHealth, PrivilegeMode};

/// The agent has no usable system certificate store, so no HTTPS client can
/// be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the system certificate store is unavailable")]
pub struct TlsUnavailable;

/// What the user is told to do about [`TlsUnavailable`].
pub const TLS_FIX: &str = "Install the ca-certificates package and restart the service.";

type BuildFn = dyn Fn(reqwest::ClientBuilder) -> Result<reqwest::Client, String> + Send + Sync;

/// Shared and cheap to clone.
#[derive(Clone)]
pub struct HttpClients {
    inner: Arc<Inner>,
}

struct Inner {
    build: Box<BuildFn>,
    /// The last build failure, `None` after a success. Doubles as the
    /// "already logged" marker so a failing feature logs once, not per use.
    failure: Mutex<Option<String>>,
}

impl HttpClients {
    /// Builds clients with the platform's certificate store.
    pub fn system() -> Self {
        Self::with_builder(|builder| builder.build().map_err(|err| err.to_string()))
    }

    /// Builds clients through `build`; tests inject a failing one.
    pub fn with_builder(
        build: impl Fn(reqwest::ClientBuilder) -> Result<reqwest::Client, String>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                build: Box::new(build),
                failure: Mutex::new(None),
            }),
        }
    }

    /// Builds one client from `builder`. A failure is logged the first time
    /// it happens (and again only after a later success).
    pub fn build(
        &self,
        builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::Client, TlsUnavailable> {
        match (self.inner.build)(builder) {
            Ok(client) => {
                *self.inner.failure.lock() = None;
                Ok(client)
            }
            Err(reason) => {
                let mut failure = self.inner.failure.lock();
                if failure.is_none() {
                    tracing::warn!(
                        %reason,
                        "no HTTPS client could be built; update checks are unavailable"
                    );
                }
                *failure = Some(reason);
                Err(TlsUnavailable)
            }
        }
    }

    /// A client built from `configure` on first use and then reused.
    pub fn lazy(
        &self,
        configure: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync + 'static,
    ) -> LazyClient {
        LazyClient {
            clients: self.clone(),
            configure: Box::new(configure),
            cell: std::sync::OnceLock::new(),
        }
    }

    /// Why the last build failed, if it did.
    pub fn failure(&self) -> Option<String> {
        self.inner.failure.lock().clone()
    }

    /// Health for the agent `Status` collector list.
    pub fn health_collector(&self, privilege_mode: PrivilegeMode) -> Arc<dyn Collector> {
        Arc::new(HttpHealth {
            clients: self.clone(),
            privilege_mode,
        })
    }
}

impl Default for HttpClients {
    fn default() -> Self {
        Self::system()
    }
}

impl std::fmt::Debug for HttpClients {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClients")
            .field("failure", &self.failure())
            .finish()
    }
}

/// One client, built from the shared [`HttpClients`] on first use and cached
/// once it exists. A failed build is retried on the next use.
pub struct LazyClient {
    clients: HttpClients,
    configure: Box<dyn Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + Sync>,
    cell: std::sync::OnceLock<reqwest::Client>,
}

impl LazyClient {
    pub fn get(&self) -> Result<&reqwest::Client, TlsUnavailable> {
        if let Some(client) = self.cell.get() {
            return Ok(client);
        }
        let client = self
            .clients
            .build((self.configure)(reqwest::Client::builder()))?;
        Ok(self.cell.get_or_init(|| client))
    }
}

/// Reports HTTPS as unsupported while no client can be built. The only
/// thing that stops a build is a missing system certificate store, a
/// property of the host rather than a fault, and the fix stays in the reason.
struct HttpHealth {
    clients: HttpClients,
    privilege_mode: PrivilegeMode,
}

#[async_trait]
impl Collector for HttpHealth {
    fn name(&self) -> &str {
        "updates.https"
    }

    fn privilege_mode(&self) -> PrivilegeMode {
        self.privilege_mode
    }

    async fn start(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), CollectorError> {
        Ok(())
    }

    fn health(&self) -> CollectorHealth {
        match self.clients.failure() {
            None => CollectorHealth::Healthy,
            Some(_) => CollectorHealth::unsupported(format!(
                "Update checks need the system certificate store. {TLS_FIX}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failing() -> HttpClients {
        HttpClients::with_builder(|_| Err("no CA certificates".to_string()))
    }

    #[test]
    fn a_failed_build_reports_tls_unavailable_and_unsupported_health() {
        let clients = failing();
        let health = clients.health_collector(PrivilegeMode::Degraded);
        assert_eq!(health.health(), CollectorHealth::Healthy);

        let lazy = clients.lazy(|b| b);
        assert_eq!(lazy.get().err(), Some(TlsUnavailable));
        assert_eq!(lazy.get().err(), Some(TlsUnavailable));

        let CollectorHealth::Unsupported { reason } = health.health() else {
            panic!("expected unsupported");
        };
        assert!(reason.contains("ca-certificates"), "{reason}");
    }

    #[test]
    fn a_working_builder_builds_once_and_reuses_the_client() {
        let lazy = HttpClients::system().lazy(|b| b);
        let first = lazy.get().expect("client") as *const reqwest::Client;
        let second = lazy.get().expect("client") as *const reqwest::Client;
        assert_eq!(first, second);
    }
}
