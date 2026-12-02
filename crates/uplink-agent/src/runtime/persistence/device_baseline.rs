//! [`BaselineStore`] over `DeviceBaselineRepo`: the devices and hardware last
//! seen, so a restart diffs against them instead of re-reporting everything.

use async_trait::async_trait;
use uplink_collectors::error::PersistError;
use uplink_collectors::host_changes::common::{BaselineEntry, BaselineStore};
use uplink_proto::host_changes::{DeviceClass, DeviceInfo};
use uplink_store::repos::device_baseline::{DeviceBaselineRepo, DeviceSighting};

use super::StoreBridge;

pub struct StoreBaselineStore {
    repo: DeviceBaselineRepo,
}

impl StoreBaselineStore {
    pub fn new(repo: DeviceBaselineRepo) -> Self {
        Self { repo }
    }
}

fn sightings(devices: &[DeviceInfo], seen_unix_ms: i64) -> Vec<DeviceSighting> {
    devices
        .iter()
        .map(|device| DeviceSighting {
            device_id: device.id.clone(),
            class: device.class.id().to_string(),
            name: device.name.clone(),
            details: device.details.clone(),
            seen_unix_ms,
        })
        .collect()
}

#[async_trait]
impl BaselineStore for StoreBaselineStore {
    async fn load(&self) -> Result<Vec<BaselineEntry>, PersistError> {
        let rows = self.repo.load_all().map_err(StoreBridge::error)?;
        Ok(rows
            .into_iter()
            .map(|row| BaselineEntry {
                device: DeviceInfo {
                    id: row.device_id,
                    // A class this build does not know cannot be diffed
                    // against a scan, so it is kept as `Other`.
                    class: DeviceClass::from_id(&row.class).unwrap_or(DeviceClass::Other),
                    name: row.name,
                    details: row.details,
                },
                present: row.present,
            })
            .collect())
    }

    async fn upsert(&self, devices: &[DeviceInfo], seen_unix_ms: i64) -> Result<(), PersistError> {
        self.repo
            .upsert_many(sightings(devices, seen_unix_ms))
            .await
            .map_err(StoreBridge::error)
    }

    async fn commit(
        &self,
        devices: &[DeviceInfo],
        seen_unix_ms: i64,
        absent: &[String],
    ) -> Result<(), PersistError> {
        self.repo
            .apply_scan(sightings(devices, seen_unix_ms), absent.to_vec())
            .await
            .map(|_| ())
            .map_err(StoreBridge::error)
    }

    async fn mark_absent(&self, ids: &[String]) -> Result<(), PersistError> {
        self.repo
            .mark_absent(ids.to_vec())
            .await
            .map_err(StoreBridge::error)
    }
}

#[cfg(test)]
mod tests {
    use uplink_collectors::host_changes::common::Baseline;

    use super::*;
    use crate::runtime::test_support::TempStore;

    fn monitor(id: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            class: DeviceClass::Monitor,
            name: name.into(),
            details: Some("2560x1440".into()),
        }
    }

    #[tokio::test]
    async fn rows_round_trip_with_presence_and_seed_markers() {
        let temp = TempStore::open().await;
        let adapter = StoreBaselineStore::new(temp.store.device_baseline());
        assert!(adapter.load().await.expect("empty").is_empty());

        let marker = Baseline::seed_marker(DeviceClass::Monitor);
        adapter
            .upsert(
                &[marker.clone(), monitor("m1", "A"), monitor("m2", "B")],
                10,
            )
            .await
            .expect("upsert");
        adapter.mark_absent(&["m2".into()]).await.expect("absent");

        let rows = adapter.load().await.expect("load");
        let find = |id: &str| rows.iter().find(|row| row.device.id == id).expect(id);
        assert_eq!(find("m1").device, monitor("m1", "A"));
        assert!(find("m1").present);
        assert!(!find("m2").present);
        assert_eq!(find(&marker.id).device.class, DeviceClass::Monitor);

        let baseline = Baseline::from_entries(rows);
        assert!(baseline.is_seeded(DeviceClass::Monitor));
        assert_eq!(baseline.present(DeviceClass::Monitor).count(), 1);
    }
}
