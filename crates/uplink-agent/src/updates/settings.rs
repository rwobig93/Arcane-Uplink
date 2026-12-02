//! [`UpdateSettingsRepo`]: `updates.settings` in the agent settings store
//! (`SettingsRepo` behind `uplink_collectors::service::SettingsStore`).

use std::sync::Arc;

use uplink_collectors::error::PersistError;
use uplink_collectors::service::{settings_key, SettingsStore};
use uplink_proto::updates::{
    UpdateSettings, MAX_CHECK_INTERVAL_HOURS, MIN_CHECK_INTERVAL_HOURS, PILLAR,
};

pub const SETTINGS_NAME: &str = "settings";

#[derive(Clone)]
pub struct UpdateSettingsRepo {
    store: Arc<dyn SettingsStore>,
}

impl UpdateSettingsRepo {
    pub fn new(store: Arc<dyn SettingsStore>) -> Self {
        Self { store }
    }

    pub fn key() -> String {
        settings_key(PILLAR, SETTINGS_NAME)
    }

    /// Stored settings, or the defaults when absent. An unreadable value also
    /// yields the defaults, which keep `auto_update` off.
    pub async fn load(&self) -> UpdateSettings {
        self.store
            .load_or_default(&Self::key())
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(%err, "update settings unreadable; using defaults");
                UpdateSettings::default()
            })
    }

    pub async fn save(&self, settings: &UpdateSettings) -> Result<(), PersistError> {
        self.store.save_typed(&Self::key(), settings).await
    }

    /// Refuses windows with a bound outside `0..1440` and check intervals
    /// outside the supported hour range; nothing is clamped.
    pub fn validate(settings: &UpdateSettings) -> Result<(), String> {
        if !(MIN_CHECK_INTERVAL_HOURS..=MAX_CHECK_INTERVAL_HOURS)
            .contains(&settings.check_interval_hours)
        {
            return Err(format!(
                "check_interval_hours must be between {MIN_CHECK_INTERVAL_HOURS} and {MAX_CHECK_INTERVAL_HOURS}"
            ));
        }
        if settings.allowed_hours.is_valid() {
            Ok(())
        } else {
            Err("allowed_hours minutes must be below 1440".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uplink_collectors::service::MemorySettingsStore;
    use uplink_proto::schedule::QuietHours;

    fn repo() -> (Arc<dyn SettingsStore>, UpdateSettingsRepo) {
        let store: Arc<dyn SettingsStore> = Arc::new(MemorySettingsStore::default());
        (store.clone(), UpdateSettingsRepo::new(store))
    }

    #[tokio::test]
    async fn absent_settings_load_as_the_defaults() {
        let (_, repo) = repo();
        assert_eq!(repo.load().await, UpdateSettings::default());
        assert_eq!(UpdateSettingsRepo::key(), "updates.settings");
    }

    #[tokio::test]
    async fn settings_round_trip_through_the_store() {
        let (_, repo) = repo();
        let settings = UpdateSettings {
            check_enabled: false,
            check_interval_hours: 24,
            auto_update: true,
            allowed_hours: QuietHours {
                enabled: true,
                start_minute_of_day: 23 * 60,
                end_minute_of_day: 60,
            },
        };
        repo.save(&settings).await.unwrap();
        assert_eq!(repo.load().await, settings);
    }

    #[tokio::test]
    async fn corrupt_settings_fall_back_to_auto_update_off() {
        let (store, repo) = repo();
        store
            .save(&UpdateSettingsRepo::key(), vec![0xC1])
            .await
            .unwrap();
        let loaded = repo.load().await;
        assert!(!loaded.auto_update);
        assert_eq!(loaded, UpdateSettings::default());
    }

    #[test]
    fn out_of_range_minutes_are_refused() {
        let mut settings = UpdateSettings::default();
        assert!(UpdateSettingsRepo::validate(&settings).is_ok());
        settings.allowed_hours.end_minute_of_day = 1440;
        assert!(UpdateSettingsRepo::validate(&settings).is_err());
    }

    #[test]
    fn interval_outside_one_to_168_hours_is_refused() {
        let with = |hours| UpdateSettings {
            check_interval_hours: hours,
            ..UpdateSettings::default()
        };
        for ok in [1, 12, 168] {
            assert!(UpdateSettingsRepo::validate(&with(ok)).is_ok(), "{ok}");
        }
        for bad in [0, 169, u32::MAX] {
            assert!(UpdateSettingsRepo::validate(&with(bad)).is_err(), "{bad}");
        }
    }
}
