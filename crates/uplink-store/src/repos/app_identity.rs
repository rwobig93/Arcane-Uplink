//! `app_identity` repository: the stable identity table every other
//! app/process-scoped domain (metrics series, installs, network flows,
//! actions log) references.

use rusqlite::{params, OptionalExtension};
use uplink_core::identity::AppIdentity;

use crate::error::StoreError;
use crate::pool::ReaderPool;
use crate::timeutil::{from_unix_ms, to_unix_ms};
use crate::writer::StoreWriter;

#[derive(Clone)]
pub struct AppIdentityRepo {
    pub(crate) writer: StoreWriter,
    pub(crate) pool: ReaderPool,
}

impl AppIdentityRepo {
    /// Inserts `identity` if `id` is new, otherwise updates `last_seen` (and
    /// every other column, in case attributes like `file_hash`/`signer`
    /// were resolved after the first sighting) to match `identity`.
    pub async fn upsert(&self, identity: &AppIdentity) -> Result<(), StoreError> {
        let identity = identity.clone();
        self.writer
            .submit(move |tx| {
                tx.execute(
                    "INSERT INTO app_identity
                        (id, exe_path, file_hash, signer, windows_service, systemd_unit, cgroup_path, first_seen_unix_ms, last_seen_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(id) DO UPDATE SET
                        exe_path = excluded.exe_path,
                        file_hash = excluded.file_hash,
                        signer = excluded.signer,
                        windows_service = excluded.windows_service,
                        systemd_unit = excluded.systemd_unit,
                        cgroup_path = excluded.cgroup_path,
                        last_seen_unix_ms = excluded.last_seen_unix_ms",
                    params![
                        identity.id,
                        identity.exe_path,
                        identity.file_hash,
                        identity.signer,
                        identity.windows_service,
                        identity.systemd_unit,
                        identity.cgroup_path,
                        to_unix_ms(identity.first_seen),
                        to_unix_ms(identity.last_seen),
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub fn get(&self, id: &str) -> Result<Option<AppIdentity>, StoreError> {
        let conn = self.pool.get()?;
        let identity = conn
            .query_row(
                "SELECT id, exe_path, file_hash, signer, windows_service, systemd_unit, cgroup_path, first_seen_unix_ms, last_seen_unix_ms
                 FROM app_identity WHERE id = ?1",
                params![id],
                Self::from_row,
            )
            .optional()?;
        Ok(identity)
    }

    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AppIdentity> {
        Ok(AppIdentity {
            id: row.get(0)?,
            exe_path: row.get(1)?,
            file_hash: row.get(2)?,
            signer: row.get(3)?,
            windows_service: row.get(4)?,
            systemd_unit: row.get(5)?,
            cgroup_path: row.get(6)?,
            first_seen: from_unix_ms(row.get(7)?),
            last_seen: from_unix_ms(row.get(8)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::open_test_store;

    #[tokio::test]
    async fn upsert_then_get_round_trips_identity() {
        let store = open_test_store().await;
        let identity = uplink_core::identity::AppIdentity::new(
            "/usr/bin/app",
            None,
            Some("app.service".to_string()),
            uplink_core::time::now(),
        );
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("upsert");

        let fetched = store
            .app_identities()
            .get(&identity.id)
            .expect("get")
            .expect("identity should exist");
        assert_eq!(fetched.id, identity.id);
        assert_eq!(fetched.exe_path, identity.exe_path);
    }

    #[tokio::test]
    async fn upsert_is_idempotent_and_updates_last_seen() {
        let store = open_test_store().await;
        // Storage is millisecond-precision (see `crate::timeutil`); start
        // from an already ms-truncated timestamp so equality checks against
        // values read back from the db aren't tripped up by sub-ms noise
        // that was never going to round-trip.
        let first_seen =
            crate::timeutil::from_unix_ms(crate::timeutil::to_unix_ms(uplink_core::time::now()));
        let mut identity =
            uplink_core::identity::AppIdentity::new("/usr/bin/app", None, None, first_seen);
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("first upsert");

        identity.last_seen = first_seen + time::Duration::seconds(60);
        store
            .app_identities()
            .upsert(&identity)
            .await
            .expect("second upsert");

        let fetched = store
            .app_identities()
            .get(&identity.id)
            .expect("get")
            .expect("identity should exist");
        assert_eq!(fetched.first_seen, first_seen);
        assert_eq!(fetched.last_seen, identity.last_seen);
    }
}
