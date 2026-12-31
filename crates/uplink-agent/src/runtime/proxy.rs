//! [`ProxyService`]: the saved proxy setting, its user name and password, and
//! the test request. Implements the `agent` pillar's [`ProxyControl`].
//!
//! The setting is a settings row, the user name and password are one entry of
//! the secret store. No transaction spans the two, so that entry also names
//! the proxy it belongs to and is only ever used for that one: whatever an
//! interrupted change leaves behind, a password never reaches another proxy.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Response;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::time::Instant;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_core::net_guard::{
    BypassList, GuardError, ProxyConfigError, ProxyError, ProxyLogin, ProxyOrigin, ProxyServer,
    ProxySetting,
};
use uplink_proto::agent::{
    self, EffectiveProxy, ProxyChange, ProxyConfig, ProxyLoginChange, ProxyMode, ProxyTest,
    ProxyView,
};
use uplink_proto::error::{ErrorCode, RemoteError};

use crate::agent_pillar::ProxyControl;
use crate::alerts::secrets::SecretStore;
use crate::http_clients::{FetchError, HttpClients, TLS_FIX};
use crate::updates::checker::ReleaseEndpoints;

/// Settings row holding [`ProxyConfig`].
pub const SETTINGS_NAME: &str = "proxy";
/// Key of the [`StoredLogin`] in the secret store; one of
/// `crate::alerts::secrets::ReservedIds`.
pub const LOGIN_KEY: &str = "arcane-uplink.proxy-login";

/// Least time between the starts of two test requests.
pub const MIN_TEST_SPACING: Duration = Duration::from_secs(10);
/// Longest one test request takes, name lookups and redirects included.
const TEST_LIMIT: Duration = Duration::from_secs(20);

/// The secret store entry. Not `Debug`, so it cannot reach a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredLogin {
    /// The address it belongs to, as [`Checked`] writes it.
    proxy: String,
    username: String,
    password: String,
}

impl StoredLogin {
    fn login(&self) -> Result<ProxyLogin, ProxyConfigError> {
        ProxyLogin::new(&self.username, &self.password)
    }
}

/// The secret store may hold an entry that could not be read or deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LoginUnknown;

/// A [`ProxyConfig`] that can be used, with the address in the one form that
/// is stored, shown and compared.
struct Checked {
    config: ProxyConfig,
    server: Option<ProxyServer>,
    bypass: BypassList,
}

impl Checked {
    fn new(config: ProxyConfig) -> Result<Self, ProxyConfigError> {
        let server = match config.address.trim() {
            "" if config.mode != ProxyMode::Manual => None,
            address => Some(ProxyServer::parse(address)?),
        };
        let entries = config.bypass.iter().map(|entry| entry.trim().to_string());
        let config = ProxyConfig {
            mode: config.mode,
            address: server.as_ref().map(ToString::to_string).unwrap_or_default(),
            bypass: entries.filter(|entry| !entry.is_empty()).collect(),
        };
        Ok(Self {
            bypass: BypassList::parse(&config.bypass)?,
            server,
            config,
        })
    }

    fn setting(&self, login: Option<&StoredLogin>) -> Result<ProxySetting, ProxyConfigError> {
        let server = match (self.config.mode, &self.server) {
            (ProxyMode::System, _) => return Ok(ProxySetting::System),
            (ProxyMode::Off, _) => return Ok(ProxySetting::Off),
            (ProxyMode::Manual, None) => return Err(ProxyConfigError::Malformed),
            (ProxyMode::Manual, Some(server)) => server.clone(),
        };
        let server = match login.filter(|login| login.proxy == self.config.address) {
            Some(login) => server.with_login(login.login()?),
            None => server,
        };
        Ok(ProxySetting::Manual {
            server,
            bypass: self.bypass.clone(),
        })
    }
}

struct State {
    /// `None` when the stored row could not be read.
    config: Option<ProxyConfig>,
    login: Result<Option<StoredLogin>, LoginUnknown>,
}

pub struct ProxyService {
    settings: Arc<dyn SettingsStore>,
    secrets: Arc<dyn SecretStore>,
    clients: HttpClients,
    update_address: ReleaseEndpoints,
    state: Mutex<State>,
    /// When the last test began; locked while one runs.
    last_test: Mutex<Option<Instant>>,
}

impl ProxyService {
    /// Reads the saved setting and applies it to the router of `clients`. Run
    /// it before anything sends a request.
    pub async fn load(
        settings: Arc<dyn SettingsStore>,
        secrets: Arc<dyn SecretStore>,
        clients: HttpClients,
        update_address: ReleaseEndpoints,
    ) -> Arc<Self> {
        let saved = match settings.load_or_default(&Self::settings_key()).await {
            Ok(config) => Checked::new(config).map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        };
        let mut login = Self::read_login(&*secrets);
        let setting = match &saved {
            Ok(saved) => {
                // Left behind by an interrupted change.
                if matches!(&login, Ok(Some(found)) if found.proxy != saved.config.address) {
                    login = Self::write_login(&*secrets, None).map(|()| None);
                }
                saved
                    .setting(login.as_ref().ok().and_then(Option::as_ref))
                    .unwrap_or(ProxySetting::Unreadable)
            }
            Err(reason) => {
                tracing::error!(%reason, "proxy setting unreadable; requests that need a proxy fail");
                ProxySetting::Unreadable
            }
        };
        clients.proxy().set(&setting);
        Arc::new(Self {
            settings,
            secrets,
            clients,
            update_address,
            state: Mutex::new(State {
                config: saved.ok().map(|saved| saved.config),
                login,
            }),
            last_test: Mutex::new(None),
        })
    }

    fn settings_key() -> String {
        settings_key(agent::PILLAR, SETTINGS_NAME)
    }

    fn read_login(secrets: &dyn SecretStore) -> Result<Option<StoredLogin>, LoginUnknown> {
        let stored = secrets.get(LOGIN_KEY).map_err(|err| {
            tracing::warn!(%err, "proxy sign-in data unreadable");
            LoginUnknown
        })?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        // The parser's message may quote the entry, so it is dropped.
        match serde_json::from_str::<StoredLogin>(&stored) {
            Ok(login) if login.login().is_ok() => Ok(Some(login)),
            _ => {
                tracing::warn!("proxy sign-in data damaged");
                Err(LoginUnknown)
            }
        }
    }

    fn write_login(
        secrets: &dyn SecretStore,
        login: Option<&StoredLogin>,
    ) -> Result<(), LoginUnknown> {
        let written = match login {
            None => secrets.delete(LOGIN_KEY),
            Some(login) => serde_json::to_string(login)
                .map_err(Into::into)
                .and_then(|entry| secrets.set(LOGIN_KEY, &entry)),
        };
        written.map_err(|err| {
            tracing::warn!(%err, "proxy sign-in data not written");
            LoginUnknown
        })
    }

    fn effective(&self, scheme: &str) -> Option<EffectiveProxy> {
        let proxy = self.clients.proxy().effective(scheme)?;
        let server = proxy.server.ok();
        Some(EffectiveProxy {
            address: server.as_ref().map(ToString::to_string),
            signs_in: server.is_some_and(|server| server.login().is_some()),
            origin: match proxy.origin {
                ProxyOrigin::Setting => agent::ProxyOrigin::Setting,
                ProxyOrigin::Variable(name) => agent::ProxyOrigin::Variable(name.into()),
            },
        })
    }

    fn view_of(&self, state: &State) -> ProxyView {
        let login = state.login.as_ref().ok().and_then(Option::as_ref);
        let problem = match state {
            State { config: None, .. } => Some(
                "The saved proxy setting could not be read, so requests that need a proxy fail. Save it again.",
            ),
            State { login: Err(_), .. } => {
                Some("The saved proxy user name and password could not be read. Enter them again.")
            }
            _ => None,
        };
        ProxyView {
            config: state.config.clone().unwrap_or_default(),
            username_set: login.is_some(),
            password_set: login.is_some_and(|login| !login.password.is_empty()),
            http: self.effective("http"),
            https: self.effective("https"),
            problem: problem.map(Into::into),
        }
    }

    /// The sign-in data to store with `address`.
    fn changed_login(
        state: &State,
        address: &str,
        change: ProxyLoginChange,
    ) -> Result<Result<Option<StoredLogin>, LoginUnknown>, ProxyConfigError> {
        let same_address = state
            .config
            .as_ref()
            .is_some_and(|config| config.address == address);
        Ok(match (change, &state.login) {
            (ProxyLoginChange::Keep, Ok(login)) => {
                Ok(login.clone().filter(|login| login.proxy == address))
            }
            (ProxyLoginChange::Keep, Err(LoginUnknown)) if same_address => Err(LoginUnknown),
            (ProxyLoginChange::Keep, Err(LoginUnknown)) | (ProxyLoginChange::Remove, _) => Ok(None),
            (ProxyLoginChange::Set { username, password }, _) => {
                if address.is_empty() {
                    return Err(ProxyConfigError::Malformed);
                }
                let login = StoredLogin {
                    proxy: address.to_string(),
                    username: username.0,
                    password: password.0,
                };
                login.login()?;
                Ok(Some(login))
            }
        })
    }

    /// Why a test did not reach the update address, in words that quote
    /// nothing the other side sent.
    fn problem(outcome: Result<Response, FetchError>) -> Option<String> {
        match outcome {
            Ok(response) if response.status().is_success() => None,
            Ok(response) => Some(format!(
                "The update server answered with HTTP {}.",
                response.status().as_u16()
            )),
            Err(FetchError::Proxy(err)) => Some(err.to_string()),
            Err(FetchError::Tls(_)) => Some(format!(
                "The test needs the system certificate store. {TLS_FIX}"
            )),
            Err(FetchError::Destination(
                GuardError::ResolutionFailed | GuardError::Unresolvable,
            )) => Some("The name of the update server could not be resolved.".into()),
            Err(FetchError::Destination(_) | FetchError::TooManyRedirects(_)) => {
                Some("The update server redirected to an address that is not allowed.".into())
            }
            Err(FetchError::TimedOut) => Some(Self::timed_out()),
            Err(FetchError::Transport(err)) if err.is_timeout() => Some(Self::timed_out()),
            Err(FetchError::Transport(_)) => {
                Some("No secure connection to the update server could be made.".into())
            }
        }
    }

    /// Whether the test failed before anything was sent.
    fn unsent(outcome: &Result<Response, FetchError>) -> bool {
        matches!(
            outcome,
            Err(FetchError::Proxy(
                ProxyError::Unusable
                    | ProxyError::Unreadable
                    | ProxyError::Blocked { .. }
                    | ProxyError::NotFound
            ))
        )
    }

    fn timed_out() -> String {
        "The update server did not answer in time.".into()
    }
}

#[async_trait]
impl ProxyControl for ProxyService {
    async fn view(&self) -> Result<ProxyView, RemoteError> {
        Ok(self.view_of(&*self.state.lock().await))
    }

    async fn set(&self, change: ProxyChange) -> Result<ProxyView, RemoteError> {
        let refused =
            |err: ProxyConfigError| RemoteError::new(ErrorCode::BadRequest, err.to_string());
        let failed = |message: &str| RemoteError::new(ErrorCode::Internal, message);
        change.validate()?;
        let checked = Checked::new(change.config).map_err(refused)?;
        let mut state = self.state.lock().await;
        let login =
            Self::changed_login(&state, &checked.config.address, change.login).map_err(refused)?;
        let stored = login.as_ref().ok().and_then(Option::as_ref);
        let setting = checked.setting(stored).map_err(refused)?;
        let rewritten = login != state.login;
        if rewritten {
            Self::write_login(&*self.secrets, stored).map_err(|_| {
                failed("The proxy user name and password could not be stored. Nothing was changed.")
            })?;
        }
        let saved = self
            .settings
            .save_typed(&Self::settings_key(), &checked.config)
            .await;
        if let Err(err) = saved {
            tracing::warn!(%err, "proxy setting not saved");
            if rewritten {
                state.login = match &state.login {
                    Ok(previous) => Self::write_login(&*self.secrets, previous.as_ref())
                        .map(|()| previous.clone()),
                    Err(unknown) => Err(*unknown),
                };
            }
            return Err(failed("The proxy setting could not be saved."));
        }
        self.clients.proxy().set(&setting);
        *state = State {
            config: Some(checked.config),
            login,
        };
        Ok(self.view_of(&state))
    }

    async fn test(&self) -> Result<ProxyTest, RemoteError> {
        let too_soon = || {
            RemoteError::new(
                ErrorCode::ResourceExhausted,
                "The proxy was tested a moment ago. Try again in a few seconds.",
            )
        };
        let mut last = self.last_test.try_lock().map_err(|_| too_soon())?;
        if last.is_some_and(|at| at.elapsed() < MIN_TEST_SPACING) {
            return Err(too_soon());
        }
        *last = Some(Instant::now());

        let client = self.update_address.client(&self.clients, TEST_LIMIT);
        let url = &self.update_address.manifest_url;
        let mut proxied = false;
        let outcome = tokio::time::timeout(TEST_LIMIT, async {
            proxied = client.uses_proxy(url).await?;
            client.get(url).await
        })
        .await
        .unwrap_or(Err(FetchError::TimedOut));
        Ok(ProxyTest {
            proxied: proxied || matches!(outcome, Err(FetchError::Proxy(_))),
            unsent: Self::unsent(&outcome),
            problem: Self::problem(outcome),
        })
    }
}

#[cfg(test)]
mod tests;
