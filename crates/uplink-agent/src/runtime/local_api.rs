//! [`LocalApiService`]: owns the local REST API's configuration, token and
//! listener lifecycle, and implements the `agent` pillar's
//! [`LocalApiControl`].
//!
//! Fail-closed rules this type enforces:
//!
//! - Disabled by default. An absent settings row decodes to
//!   [`LocalApiConfig::default`], which is `enabled: false`.
//! - A missing or too-short token means the listener does **not** start. The
//!   agent keeps running and the reason is reported through
//!   [`LocalApiView::problem`]; the API is never served without a token.
//! - The token lives in the same store as notifier secrets (OS keyring on
//!   Windows/macOS, `0600` file on Linux - `crate::alerts::secrets`) and is
//!   returned exactly once, at generation.
//! - The bind address is never configurable: [`LocalApi::bind`] hardcodes
//!   `127.0.0.1` (threat model T1).

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::agent::{LocalApiConfig as WireConfig, LocalApiView};

use crate::alerts::secrets::SecretStore;
use crate::local_api::control::LocalApiControl;
use crate::local_api::token::ApiToken;
use crate::local_api::{LocalApi, LocalApiConfig, LocalApiError, ReadSource};

/// Settings row holding [`WireConfig`].
pub const SETTINGS_NAME: &str = "local-api";
/// Key the bearer token is stored under in the secret store; one of
/// `crate::alerts::secrets::ReservedIds`.
pub const TOKEN_KEY: &str = "local-api.token";

type Api = LocalApi<Arc<dyn ReadSource>>;

/// A running listener and the address it actually bound.
struct Listener {
    address: SocketAddr,
    api: Arc<Api>,
    /// `None` only after [`Self::stop`] has taken it.
    task: Option<JoinHandle<()>>,
}

impl Listener {
    /// Aborts the accept loop and *waits* for the task to end.
    ///
    /// Aborting alone is not enough: the task owns the `TcpListener`, and an
    /// aborted task only drops its future - and with it the socket - once the
    /// runtime polls it again. Without this await the port stays open for a
    /// moment after the API has already reported itself disabled, which is a
    /// fail-open window on a surface that is meant to be off.
    /// Why the listener is not serving, if it is not.
    fn fault(&self) -> Option<String> {
        if self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            return Some("the local API listener stopped unexpectedly".into());
        }
        self.api.accept_fault()
    }

    async fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for Listener {
    /// Best effort for paths that never reach [`Self::stop`] (a panic, or the
    /// whole runtime being torn down).
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

pub struct LocalApiService {
    settings: Arc<dyn SettingsStore>,
    secrets: Arc<dyn SecretStore>,
    source: Arc<dyn ReadSource>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    config: WireConfig,
    listener: Option<Listener>,
    /// Why the listener is not running while the config says it should be.
    problem: Option<String>,
}

impl LocalApiService {
    pub fn new(
        settings: Arc<dyn SettingsStore>,
        secrets: Arc<dyn SecretStore>,
        source: Arc<dyn ReadSource>,
    ) -> Self {
        Self {
            settings,
            secrets,
            source,
            state: Mutex::new(State::default()),
        }
    }

    fn settings_key() -> String {
        settings_key(uplink_proto::agent::PILLAR, SETTINGS_NAME)
    }

    /// Loads the persisted configuration and starts the listener if it is
    /// enabled *and* a strong token exists. Call once at agent startup.
    pub async fn start_from_settings(&self) {
        let config: WireConfig = match self.settings.load_or_default(&Self::settings_key()).await {
            Ok(config) => config,
            Err(err) => {
                // Unreadable settings must not silently enable a listener.
                tracing::warn!(%err, "local api settings unreadable; keeping it disabled");
                WireConfig::default()
            }
        };
        self.state.lock().config = config;
        if !config.enabled {
            tracing::debug!("local api disabled");
            return;
        }
        if let Err(problem) = self.restart().await {
            tracing::error!(%problem, "local api enabled but not started");
        }
    }

    /// Persists `config`, then starts or stops the listener to match it.
    async fn apply(&self, config: WireConfig) -> Result<LocalApiView, String> {
        self.settings
            .save_typed(&Self::settings_key(), &config)
            .await
            .map_err(|err| format!("saving local api settings: {err}"))?;
        self.state.lock().config = config;
        if config.enabled {
            // A refusal is reported through the view, not swallowed: the
            // caller needs to see "enabled, but no token yet".
            if let Err(problem) = self.restart().await {
                tracing::warn!(%problem, "local api not started");
            }
        } else {
            self.stop().await;
        }
        Ok(self.view_now())
    }

    /// Reads the stored token, refusing a missing or weak one.
    fn token(&self) -> Result<String, String> {
        let stored = self
            .secrets
            .get(TOKEN_KEY)
            .map_err(|err| format!("reading the local api token: {err}"))?;
        let Some(token) = stored else {
            return Err(
                "no local API token has been generated yet - generate one before enabling it"
                    .into(),
            );
        };
        if !ApiToken::is_strong(&token) {
            return Err(format!(
                "the stored local API token is shorter than {} characters; generate a new one",
                crate::local_api::MIN_TOKEN_LEN
            ));
        }
        Ok(token)
    }

    /// Stops any current listener and starts a new one. Every failure path
    /// leaves the API *not* listening and records the reason.
    async fn restart(&self) -> Result<(), String> {
        self.stop().await;
        let result = self.spawn_listener().await;
        let problem = result.as_ref().err().cloned();
        self.state.lock().problem = problem;
        result.map(|_| ())
    }

    async fn spawn_listener(&self) -> Result<(), String> {
        let config = self.state.lock().config;
        let token = self.token()?;
        let api = LocalApi::new(
            LocalApiConfig::from(config),
            token,
            Arc::clone(&self.source),
        )
        .map_err(|err: LocalApiError| err.to_string())?;
        let listener = api
            .bind()
            .await
            .map_err(|err| format!("binding 127.0.0.1:{}: {err}", config.port))?;
        let address = listener
            .local_addr()
            .map_err(|err| format!("reading the local api address: {err}"))?;
        let api = Arc::new(api);
        let task = tokio::spawn(Arc::clone(&api).serve(listener));
        tracing::info!(%address, "local api listening");
        self.state.lock().listener = Some(Listener {
            address,
            api,
            task: Some(task),
        });
        Ok(())
    }

    /// Closes the port, and does not return until it is actually closed.
    async fn stop(&self) {
        // The guard is dropped before the await: `state` is a sync mutex.
        let listener = self.state.lock().listener.take();
        if let Some(listener) = listener {
            let address = listener.address;
            listener.stop().await;
            tracing::info!(%address, "local api stopped");
        }
    }

    /// The address actually bound, for callers that configured port `0`.
    pub fn bound_address(&self) -> Option<SocketAddr> {
        self.state.lock().listener.as_ref().map(|l| l.address)
    }

    fn view_now(&self) -> LocalApiView {
        let state = self.state.lock();
        let fault = state.listener.as_ref().and_then(Listener::fault);
        LocalApiView {
            config: state.config,
            token_set: self
                .secrets
                .get(TOKEN_KEY)
                .ok()
                .flatten()
                .is_some_and(|token| ApiToken::is_strong(&token)),
            listening: state.listener.is_some() && fault.is_none(),
            problem: fault.or_else(|| state.problem.clone()),
        }
    }

    /// Stops the listener at agent shutdown.
    pub async fn shutdown(&self) {
        self.stop().await;
    }
}

#[async_trait]
impl LocalApiControl for LocalApiService {
    async fn view(&self) -> LocalApiView {
        self.view_now()
    }

    async fn set_config(&self, config: WireConfig) -> Result<LocalApiView, String> {
        self.apply(config).await
    }

    async fn rotate_token(&self) -> Result<String, String> {
        let token = ApiToken::generate().map_err(|err| err.to_string())?;
        self.secrets
            .set(TOKEN_KEY, token.expose())
            .map_err(|err| format!("storing the local api token: {err}"))?;
        // A running listener keeps checking the old value until it is rebuilt.
        if self.state.lock().config.enabled {
            if let Err(problem) = self.restart().await {
                tracing::warn!(%problem, "local api not restarted after token rotation");
            }
        }
        Ok(token.expose().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use uplink_collectors::service::MemorySettingsStore;

    use crate::alerts::secrets::SecretStoreError;

    #[derive(Default)]
    struct MemorySecrets(Mutex<BTreeMap<String, String>>);

    impl SecretStore for MemorySecrets {
        fn set(&self, key: &str, value: &str) -> Result<(), SecretStoreError> {
            self.0.lock().insert(key.into(), value.into());
            Ok(())
        }

        fn get(&self, key: &str) -> Result<Option<String>, SecretStoreError> {
            Ok(self.0.lock().get(key).cloned())
        }

        fn delete(&self, key: &str) -> Result<(), SecretStoreError> {
            self.0.lock().remove(key);
            Ok(())
        }
    }

    struct StubSource;

    #[async_trait]
    impl ReadSource for StubSource {
        async fn get(&self, resource: &str) -> Option<String> {
            (resource == "reachability").then(|| "{\"Targets\":[]}".to_string())
        }

        fn resources(&self) -> Vec<&'static str> {
            vec!["reachability"]
        }
    }

    fn service() -> (Arc<LocalApiService>, Arc<MemorySecrets>) {
        let secrets = Arc::new(MemorySecrets::default());
        let service = LocalApiService::new(
            Arc::new(MemorySettingsStore::default()),
            secrets.clone(),
            Arc::new(StubSource),
        );
        (Arc::new(service), secrets)
    }

    /// Port `0` lets the OS pick, so tests never collide on a fixed port.
    fn enabled() -> WireConfig {
        WireConfig {
            enabled: true,
            port: 0,
        }
    }

    /// One raw HTTP request against the running listener.
    async fn request(address: SocketAddr, authorization: Option<&str>) -> String {
        let mut stream = TcpStream::connect(address).await.expect("connects");
        let auth = authorization
            .map(|value| format!("Authorization: Bearer {value}\r\n"))
            .unwrap_or_default();
        let request = format!("GET /v1/reachability HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("writes request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("reads response");
        response
    }

    #[tokio::test]
    async fn it_is_disabled_until_configured_and_starts_listening_once_enabled() {
        let (service, _secrets) = service();
        service.start_from_settings().await;
        let view = service.view().await;
        assert!(!view.config.enabled, "disabled by default");
        assert!(!view.listening);
        assert!(!view.token_set);
        assert!(service.bound_address().is_none(), "no port is open");

        let token = service.rotate_token().await.expect("generates a token");
        assert!(service.view().await.token_set);
        let view = service.set_config(enabled()).await.expect("enables");
        assert!(view.listening, "{:?}", view.problem);

        let address = service.bound_address().expect("bound");
        assert!(address.ip().is_loopback(), "bound {address}");
        let response = request(address, Some(&token)).await;
        assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
        assert!(response.contains("{\"Targets\":[]}"), "{response}");
        assert!(
            !response
                .to_ascii_lowercase()
                .contains("access-control-allow"),
            "no CORS header is ever emitted"
        );

        // The same listener refuses an unauthenticated caller.
        let denied = request(address, None).await;
        assert!(denied.starts_with("HTTP/1.1 401 "), "{denied}");
        assert!(!denied.contains(&token), "the token is never echoed");

        // Disabling closes the port.
        let view = service
            .set_config(WireConfig::default())
            .await
            .expect("disables");
        assert!(!view.listening);
        assert!(service.bound_address().is_none());
        assert!(
            TcpStream::connect(address).await.is_err(),
            "the port is closed after disabling"
        );
    }

    /// Enabling without a token must not produce an unauthenticated listener.
    #[tokio::test]
    async fn enabling_without_a_token_refuses_to_listen() {
        let (service, _secrets) = service();
        let view = service.set_config(enabled()).await.expect("config saves");
        assert!(!view.listening, "no listener without a token");
        assert!(service.bound_address().is_none(), "no port is open");
        assert!(
            view.problem.is_some_and(|p| p.contains("token")),
            "the reason must name the missing token"
        );
    }

    /// A weak token stored out of band (hand-edited config, older build) is
    /// refused at startup rather than served with weak auth.
    #[tokio::test]
    async fn a_weak_stored_token_refuses_to_listen_at_startup() {
        let (service, secrets) = service();
        secrets.set(TOKEN_KEY, "short").expect("stores");
        service
            .settings
            .save_typed(&LocalApiService::settings_key(), &enabled())
            .await
            .expect("saves settings");

        service.start_from_settings().await;

        let view = service.view().await;
        assert!(view.config.enabled, "the setting is honoured");
        assert!(!view.listening, "but a weak token must not be served");
        assert!(!view.token_set, "a weak token does not count as set");
        assert!(service.bound_address().is_none());
        assert!(view.problem.is_some_and(|p| p.contains("shorter")));
    }

    /// Rotation replaces the credential: the old token stops working.
    #[tokio::test]
    async fn rotating_the_token_invalidates_the_previous_one() {
        let (service, _secrets) = service();
        let first = service.rotate_token().await.expect("first token");
        service.set_config(enabled()).await.expect("enables");
        let address = service.bound_address().expect("bound");
        assert!(request(address, Some(&first))
            .await
            .starts_with("HTTP/1.1 200 "));

        let second = service.rotate_token().await.expect("second token");
        assert_ne!(first, second, "rotation must mint a new value");
        let address = service.bound_address().expect("rebound after rotation");
        assert!(
            request(address, Some(&first))
                .await
                .starts_with("HTTP/1.1 401 "),
            "the previous token must stop working"
        );
        assert!(request(address, Some(&second))
            .await
            .starts_with("HTTP/1.1 200 "));
    }

    /// The configuration survives a restart, and so does "enabled" - but only
    /// together with the token that authenticates it.
    #[tokio::test]
    async fn settings_persist_across_a_restart() {
        let settings: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        let secrets = Arc::new(MemorySecrets::default());
        let first =
            LocalApiService::new(Arc::clone(&settings), secrets.clone(), Arc::new(StubSource));
        first.rotate_token().await.expect("token");
        first.set_config(enabled()).await.expect("enables");
        first.shutdown().await;

        let second = LocalApiService::new(settings, secrets, Arc::new(StubSource));
        second.start_from_settings().await;
        let view = second.view().await;
        assert!(view.config.enabled && view.listening, "{:?}", view.problem);
        second.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_closes_the_port() {
        let (service, _secrets) = service();
        service.rotate_token().await.expect("token");
        service.set_config(enabled()).await.expect("enables");
        let address = service.bound_address().expect("bound");
        service.shutdown().await;
        assert!(service.bound_address().is_none());
        assert!(TcpStream::connect(address).await.is_err());
    }
}
