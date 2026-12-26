//! [`TargetWatch`]: the settings store handed to the reachability pillar. It
//! tells the [`AlertsHub`] when the monitored targets were saved.

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, SettingsStore};

use super::service::AlertsHub;

pub(super) struct TargetWatch {
    inner: Arc<dyn SettingsStore>,
    hub: Weak<AlertsHub>,
    targets_key: String,
}

impl TargetWatch {
    pub(super) fn new(inner: Arc<dyn SettingsStore>, hub: Weak<AlertsHub>) -> Self {
        Self {
            inner,
            hub,
            targets_key: settings_key(uplink_proto::reachability::PILLAR, "targets"),
        }
    }
}

#[async_trait]
impl SettingsStore for TargetWatch {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, PersistError> {
        self.inner.load(key).await
    }

    async fn save(&self, key: &str, value: Vec<u8>) -> Result<(), PersistError> {
        self.inner.save(key, value).await?;
        if key == self.targets_key {
            if let Some(hub) = self.hub.upgrade() {
                hub.targets_changed().await;
            }
        }
        Ok(())
    }
}
