//! `device_baseline` repository: the devices and hardware last seen on this
//! machine, so a later inventory can be diffed against it across restarts.
//! `class` and `details` are opaque to the store.

use rusqlite::{params, Transaction};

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
                upsert_sightings(tx, sightings)?;
                Ok(())
            })
            .await
    }

    /// One scan's result in a single transaction: records `sightings` as
    /// present, then flags `absent_ids` as gone. Either both apply or, on
    /// failure, neither does. Returns the number of rows flagged absent.
    pub async fn apply_scan(
        &self,
        sightings: Vec<DeviceSighting>,
        absent_ids: Vec<String>,
    ) -> Result<usize, StoreError> {
        if sightings.is_empty() && absent_ids.is_empty() {
            return Ok(0);
        }
        self.writer
            .submit_rows_returning(sightings.len() + absent_ids.len(), move |tx| {
                upsert_sightings(tx, sightings)?;
                flag_absent(tx, absent_ids)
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
                flag_absent(tx, device_ids)?;
                Ok(())
            })
            .await
    }
}

fn upsert_sightings(tx: &Transaction<'_>, sightings: Vec<DeviceSighting>) -> rusqlite::Result<()> {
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
}

fn flag_absent(tx: &Transaction<'_>, device_ids: Vec<String>) -> rusqlite::Result<usize> {
    let mut stmt =
        tx.prepare_cached("UPDATE device_baseline SET present = 0 WHERE device_id = ?1")?;
    let mut flagged = 0;
    for device_id in device_ids {
        flagged += stmt.execute(params![device_id])?;
    }
    Ok(flagged)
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

    #[tokio::test]
    async fn apply_scan_records_sightings_and_absences_together() {
        let store = open_test_store().await;
        let repo = store.device_baseline();
        repo.upsert_many(vec![sighting("usb:1", "Mouse", 100)])
            .await
            .expect("seed");

        let flagged = repo
            .apply_scan(
                vec![sighting("usb:2", "Key", 200)],
                vec!["usb:1".into(), "usb:missing".into()],
            )
            .await
            .expect("apply");
        assert_eq!(flagged, 1);

        let rows = repo.load_all().expect("load");
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].present);
        assert!(rows[1].present);
    }

    #[tokio::test]
    async fn a_failed_apply_scan_leaves_the_previous_baseline() {
        let store = open_test_store().await;
        let repo = store.device_baseline();
        repo.upsert_many(vec![sighting("usb:1", "Mouse", 100)])
            .await
            .expect("seed");
        repo.writer
            .submit(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER refuse_absent BEFORE UPDATE OF present ON device_baseline
                     WHEN NEW.present = 0 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
                )
            })
            .await
            .expect("trigger");

        let result = repo
            .apply_scan(vec![sighting("usb:2", "Key", 200)], vec!["usb:1".into()])
            .await;
        assert!(result.is_err());

        let rows = repo.load_all().expect("load");
        assert_eq!(rows.len(), 1, "the new sighting was not kept");
        assert_eq!(rows[0].device_id, "usb:1");
        assert!(rows[0].present);
    }
}
