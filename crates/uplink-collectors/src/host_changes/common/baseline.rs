//! The persisted view of what was last seen, so a restart does not read
//! every device as new.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use uplink_proto::host_changes::{DeviceClass, DeviceInfo};

use super::diff::DiffResult;
use crate::error::PersistError;

/// Id prefix of the per-class row that records "this class has been scanned
/// once". Without it a class that had no devices on the first scan would
/// swallow its first device as baseline.
const SEED_PREFIX: &str = "seed:";

/// One stored baseline row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineEntry {
    pub device: DeviceInfo,
    pub present: bool,
}

/// Persistence behind the baseline, implemented over `uplink-store` by the
/// agent.
#[async_trait]
pub trait BaselineStore: Send + Sync {
    /// Every row, present or not, seed markers included.
    async fn load(&self) -> Result<Vec<BaselineEntry>, PersistError>;

    /// Records each device as present now; existing rows are updated.
    async fn upsert(&self, devices: &[DeviceInfo], seen_unix_ms: i64) -> Result<(), PersistError>;

    /// Flags these ids as no longer present.
    async fn mark_absent(&self, ids: &[String]) -> Result<(), PersistError>;

    /// One scan's result: `devices` recorded as present and `absent` flagged
    /// gone. Stores that can should apply both in one transaction so a
    /// failure leaves the previous baseline; this default applies them in
    /// turn.
    async fn commit(
        &self,
        devices: &[DeviceInfo],
        seen_unix_ms: i64,
        absent: &[String],
    ) -> Result<(), PersistError> {
        self.upsert(devices, seen_unix_ms).await?;
        self.mark_absent(absent).await
    }
}

/// The in-memory baseline the diff reads, kept in step with the store.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    entries: BTreeMap<String, BaselineEntry>,
    seeded: BTreeSet<DeviceClass>,
}

impl Baseline {
    pub fn from_entries(rows: impl IntoIterator<Item = BaselineEntry>) -> Self {
        let mut baseline = Self::default();
        for row in rows {
            if Self::is_seed_marker(&row.device.id) {
                baseline.seeded.insert(row.device.class);
            } else {
                baseline.entries.insert(row.device.id.clone(), row);
            }
        }
        baseline
    }

    pub fn is_seeded(&self, class: DeviceClass) -> bool {
        self.seeded.contains(&class)
    }

    pub fn get(&self, id: &str) -> Option<&BaselineEntry> {
        self.entries.get(id)
    }

    /// Devices of `class` recorded as present, ordered by id.
    pub fn present(&self, class: DeviceClass) -> impl Iterator<Item = &DeviceInfo> {
        self.entries
            .values()
            .filter(move |entry| entry.present && entry.device.class == class)
            .map(|entry| &entry.device)
    }

    /// The marker row to persist when `class` is first seeded.
    pub fn seed_marker(class: DeviceClass) -> DeviceInfo {
        DeviceInfo {
            id: format!("{SEED_PREFIX}{}", class.id()),
            class,
            name: String::new(),
            details: None,
        }
    }

    pub fn is_seed_marker(id: &str) -> bool {
        id.starts_with(SEED_PREFIX)
    }

    /// Applies a diff the store has accepted.
    pub fn apply(&mut self, result: &DiffResult) {
        for device in &result.upserts {
            if Self::is_seed_marker(&device.id) {
                self.seeded.insert(device.class);
            } else {
                self.entries.insert(
                    device.id.clone(),
                    BaselineEntry {
                        device: device.clone(),
                        present: true,
                    },
                );
            }
        }
        for id in &result.absent {
            if let Some(entry) = self.entries.get_mut(id) {
                entry.present = false;
            }
        }
    }
}
