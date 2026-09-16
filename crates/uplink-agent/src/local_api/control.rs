//! [`LocalApiControl`]: the `agent` pillar's handle on the local REST API.
//!
//! The pillar service lives in `crate::agent_pillar` and the implementation in
//! `crate::runtime::local_api`; this trait is the seam between them, kept
//! deliberately narrow. It can report state, change configuration and mint a
//! new token - there is no method that returns an existing token, so no IPC
//! command can be written that reads one back (the write-only contract
//! `uplink_proto::alerts::Secret` uses for notifier secrets).

use async_trait::async_trait;
use uplink_proto::agent::{LocalApiConfig, LocalApiView};

#[async_trait]
pub trait LocalApiControl: Send + Sync + 'static {
    /// Current configuration and listener state. Never includes the token.
    async fn view(&self) -> LocalApiView;

    /// Persists `config` and starts or stops the listener to match it.
    /// `Err` carries a user-facing reason that contains no token material.
    async fn set_config(&self, config: LocalApiConfig) -> Result<LocalApiView, String>;

    /// Mints and stores a new token, returning it exactly once. Any previous
    /// token stops working.
    async fn rotate_token(&self) -> Result<String, String>;
}

const UNAVAILABLE: &str = "this agent host has no local REST API wired";

/// Default for hosts that wire no local API (integration tests, embedders,
/// the UI's degraded in-process mode). Reports it as absent and refuses every
/// change, so "not wired" can never be mistaken for "enabled".
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableLocalApi;

#[async_trait]
impl LocalApiControl for UnavailableLocalApi {
    async fn view(&self) -> LocalApiView {
        LocalApiView {
            problem: Some(UNAVAILABLE.to_string()),
            ..LocalApiView::default()
        }
    }

    async fn set_config(&self, _config: LocalApiConfig) -> Result<LocalApiView, String> {
        Err(UNAVAILABLE.to_string())
    }

    async fn rotate_token(&self) -> Result<String, String> {
        Err(UNAVAILABLE.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_unwired_default_is_disabled_and_refuses_every_change() {
        let control = UnavailableLocalApi;
        let view = control.view().await;
        assert!(!view.config.enabled, "never reports an enabled API");
        assert!(!view.listening);
        assert!(!view.token_set);
        assert_eq!(view.problem.as_deref(), Some(UNAVAILABLE));
        assert!(control
            .set_config(LocalApiConfig {
                enabled: true,
                port: 9713
            })
            .await
            .is_err());
        assert!(control.rotate_token().await.is_err());
    }
}
