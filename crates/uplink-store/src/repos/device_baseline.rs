//! `device_baseline` repository: the devices and hardware last seen on this
//! machine, so a later inventory can be diffed against it across restarts.
//! `class` and `details` are opaque to the store.

use rusqlite::params;

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::writer::StoreWriter;

/// One device as observed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSighting {
    pub device_id: String,
    pub class: String,
    pub name: String,
    pub details: Option<String>,
    pub seen_unix_ms: i64,
}

/// One stored baseline row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceBaselineRow {
    pub device_id: String,
    pub class: String,
    pub name: String,
    pub details: Option<String>,
    pub first_seen_unix_ms: i64,
    pub last_seen_unix_ms: i64,
    pub present: bool,
}

#[derive(Clone)]
pub struct DeviceBaselineRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl DeviceBaselineRepo {
    /// Every baseline row, present or not, ordered by device id.
    pub fn load_all(&self) -> Result<Vec<DeviceBaselineRow>, StoreError> {
        let conn = self.pool.get()?;
        let mut stmt = conn.prepare(
            "SELECT device_id, class, name, details, first_seen_unix_ms, last_seen_unix_ms, present
             FROM device_baseline ORDER BY device_id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(DeviceBaselineRow {
                    device_id: row.get(0)?,
                    class: row.get(1)?,
                    name: row.get(2)?,
                    details: row.get(3)?,
                    first_seen_unix_ms: row.get(4)?,
                    last_seen_unix_ms: row.get(5)?,
                    present: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Records each sighting as present: new devices start their
    /// `first_seen`, known ones keep it and take the new class, name,
    /// details and `last_seen`.
    pub async fn upsert_many(&self, sightings: Vec<DeviceSighting>) -> Result<(), StoreError> {
        if sightings.is_empty() {
            return Ok(());
        }
        self.writer
            .submit_rows(sightings.len(), move |tx| {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO device_baseline
                         (device_id, class, name, details, first_seen_unix_ms, last_seen_unix_ms, present)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5, 1)
                     ON CONFLICT(device_id) DO UPDATE SET
                         class = excluded.class,
                         name = excluded.name,
                         details = excluded.details,
                         last_seen_unix_ms = excluded.last_seen_unix_ms,
                         present = 1",
                )?;
                for sighting in sightings {
                    stmt.execute(params![
                        sighting.device_id,
                        sighting.class,
                        sighting.name,
                        sighting.details,
                        sighting.seen_unix_ms
                    ])?;
                }
                Ok(())
            })
            .await
    }

    /// Flags `device_ids` as no longer present, keeping their rows and
    /// `last_seen`. Unknown ids are ignored.
    pub async fn mark_absent(&self, device_ids: Vec<String>) -> Result<(), StoreError> {
        if device_ids.is_empty() {
            return Ok(());
        }
        self.writer
            .submit_rows(device_ids.len(), move |tx| {
                let mut stmt = tx.prepare_cached(
                    "UPDATE device_baseline SET present = 0 WHERE device_id = ?1",
                )?;
                for device_id in device_ids {
                    stmt.execute(params![device_id])?;
                }
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::open_test_store;

    fn sighting(device_id: &str, name: &str, seen_unix_ms: i64) -> DeviceSighting {
        DeviceSighting {
            device_id: device_id.into(),
            class: "usb".into(),
            name: name.into(),
            details: Some(r#"{"vid":"046d"}"#.into()),
            seen_unix_ms,
        }
    }

    #[tokio::test]
    async fn upsert_and_absent_round_trip() {
        let store = open_test_store().await;
        let repo = store.device_baseline();
        assert!(repo.load_all().expect("empty").is_empty());

        repo.upsert_many(vec![
            sighting("usb:1", "Mouse", 100),
            sighting("usb:2", "Key", 100),
        ])
        .await
        .expect("seed");
        repo.mark_absent(vec!["usb:2".into(), "usb:missing".into()])
            .await
            .expect("absent");
        repo.upsert_many(vec![sighting("usb:1", "Mouse v2", 200)])
            .await
            .expect("update");

        let rows = repo.load_all().expect("load");
        assert_eq!(
            rows,
            vec![
                DeviceBaselineRow {
                    device_id: "usb:1".into(),
                    class: "usb".into(),
                    name: "Mouse v2".into(),
                    details: Some(r#"{"vid":"046d"}"#.into()),
                    first_seen_unix_ms: 100,
                    last_seen_unix_ms: 200,
                    present: true,
                },
                DeviceBaselineRow {
                    device_id: "usb:2".into(),
                    class: "usb".into(),
                    name: "Key".into(),
                    details: Some(r#"{"vid":"046d"}"#.into()),
                    first_seen_unix_ms: 100,
                    last_seen_unix_ms: 100,
                    present: false,
                },
            ]
        );

        repo.upsert_many(vec![sighting("usb:2", "Key", 300)])
            .await
            .expect("back");
        let back = repo.load_all().expect("load");
        assert!(back[1].present);
        assert_eq!(back[1].first_seen_unix_ms, 100);
        assert_eq!(back[1].last_seen_unix_ms, 300);
    }
}
