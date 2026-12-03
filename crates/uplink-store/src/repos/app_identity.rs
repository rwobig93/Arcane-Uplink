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

    /// Two per-pid placeholder identities with overlapping flow buckets, a
    /// "new network app" event, another event, an alert and an audit row
    /// all end up on the shared unknown-process identity after 0010.
    #[test]
    fn migration_0010_merges_unresolved_identities_into_the_unknown_process() {
        use rusqlite::{Connection, OptionalExtension};
        use rusqlite_migration::{Migrations, M};
        use uplink_core::identity::UNKNOWN_PROCESS_ID;

        const A: &str = "app-aaaaaaaaaaaaaaaa";
        const B: &str = "app-bbbbbbbbbbbbbbbb";
        const REAL: &str = "app-cccccccccccccccc";

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("store.db");
        {
            let mut conn = Connection::open(&db_path).expect("open fresh db");
            crate::schema::apply_common_pragmas(&conn).expect("pragmas");
            Migrations::new(vec![
                M::up(include_str!("../../migrations/0001_init.sql")),
                M::up(include_str!(
                    "../../migrations/0002_actions_log_rule_outcome.sql"
                )),
                M::up(include_str!(
                    "../../migrations/0003_pillar_repositories.sql"
                )),
                M::up(include_str!(
                    "../../migrations/0004_series_metadata_null_identity.sql"
                )),
                M::up(include_str!(
                    "../../migrations/0005_phase3_backend_gaps.sql"
                )),
                M::up(include_str!("../../migrations/0006_geo_asn_last_rtt.sql")),
                M::up(include_str!(
                    "../../migrations/0007_installs_last_updated_index.sql"
                )),
                M::up(include_str!("../../migrations/0008_events.sql")),
                M::up(include_str!("../../migrations/0009_event_details.sql")),
            ])
            .to_latest(&mut conn)
            .expect("apply 0001..0009 only");
            conn.execute_batch(&format!(
                r#"
                INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms) VALUES
                    ('{A}', 'unresolved:pid=100', 1000, 2000),
                    ('{B}', 'unresolved:pid=200', 500, 3000),
                    ('{REAL}', 'C:\apps\real.exe', 100, 200);
                INSERT INTO network_flows_1m
                    (app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_host_source,
                     remote_port, proto, bytes_sent, bytes_recv, connection_count, remote_country_code)
                VALUES
                    ('{A}', 60000, '1.1.1.1', 'one.one', 'dns_observed', 443, 'tcp', 10, 20, 1, 'AU'),
                    ('{B}', 60000, '1.1.1.1', NULL, NULL, 443, 'tcp', 5, NULL, 2, NULL),
                    ('{B}', 60000, '8.8.8.8', NULL, NULL, 53, 'udp', NULL, NULL, 1, NULL),
                    ('{REAL}', 60000, '1.1.1.1', NULL, NULL, 443, 'tcp', 7, 7, 1, NULL);
                INSERT INTO events (id, ts_unix_ms, kind, criticality, title, summary, source_ref, dedup_key, fields) VALUES
                    (1, 1, 'network_first_seen', 1, 'New network app: unresolved:pid=100', 's',
                        '{{"NetworkApp":{{"app_identity_id":"{A}"}}}}', 'net:{A}', '[{{"key":"app_id","value":"{A}"}}]'),
                    (2, 2, 'network_bandwidth', 1, 'Bandwidth', 's',
                        '{{"NetworkApp":{{"app_identity_id":"{B}"}}}}', 'bw:{B}', '[{{"key":"app_id","value":"{B}"}}]'),
                    (3, 3, 'network_first_seen', 1, 'New network app: real.exe', 's',
                        '{{"NetworkApp":{{"app_identity_id":"{REAL}"}}}}', 'net:{REAL}', NULL),
                    (4, 4, 'device_added', 1, 'Device added', 's', 'not json', NULL, NULL);
                INSERT INTO event_reads (user_key, event_id, read_at_unix_ms) VALUES
                    ('unix:1000', 1, 5), ('unix:1000', 3, 5);
                INSERT INTO alerts (rule_id, fired_at_unix_ms, severity, context_json) VALUES
                    ('r1', 1, 'warning', '{{"context":{{"dedup_key":"r1|{A}"}}}}');
                INSERT INTO actions_log (app_identity_id, action_kind, fired_at_unix_ms, context_json) VALUES
                    ('{B}', 'notify', 1, '{{}}');
                "#
            ))
            .expect("insert 0009-shaped rows");
        }

        let conn = crate::schema::open_writer_connection(&db_path).expect("upgrade to latest");
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert!(version >= 10);

        let ids: Vec<String> = conn
            .prepare("SELECT id FROM app_identity ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut expected = vec![REAL.to_string(), UNKNOWN_PROCESS_ID.to_string()];
        expected.sort();
        assert_eq!(ids, expected, "placeholders are deleted");
        let (exe, first, last): (String, i64, i64) = conn
            .query_row(
                "SELECT exe_path, first_seen_unix_ms, last_seen_unix_ms FROM app_identity WHERE id = ?1",
                [UNKNOWN_PROCESS_ID],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((exe.as_str(), first, last), ("unresolved", 500, 3000));

        type Flow = (
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            i64,
            Option<String>,
        );
        let flows: Vec<Flow> = conn
            .prepare(
                "SELECT app_identity_id, remote_ip, remote_host, bytes_sent, bytes_recv,
                        connection_count, remote_country_code
                 FROM network_flows_1m ORDER BY app_identity_id, remote_ip",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let unknown = UNKNOWN_PROCESS_ID.to_string();
        let mut expected_flows = vec![
            (
                unknown.clone(),
                "1.1.1.1".to_string(),
                Some("one.one".to_string()),
                Some(15),
                Some(20),
                3,
                Some("AU".to_string()),
            ),
            (unknown, "8.8.8.8".to_string(), None, None, None, 1, None),
            (
                REAL.to_string(),
                "1.1.1.1".to_string(),
                None,
                Some(7),
                Some(7),
                1,
                None,
            ),
        ];
        expected_flows.sort();
        assert_eq!(flows, expected_flows);

        type Event = (i64, Option<String>, Option<String>, Option<String>);
        let events: Vec<Event> = conn
            .prepare("SELECT id, source_ref, dedup_key, fields FROM events ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            events.iter().map(|event| event.0).collect::<Vec<_>>(),
            [2, 3, 4],
            "only the placeholder's first-seen event is deleted"
        );
        assert_eq!(
            events[0].1.as_deref(),
            Some(
                format!(r#"{{"NetworkApp":{{"app_identity_id":"{UNKNOWN_PROCESS_ID}"}}}}"#)
                    .as_str()
            )
        );
        assert_eq!(
            events[0].2.as_deref(),
            Some(format!("bw:{UNKNOWN_PROCESS_ID}").as_str())
        );
        assert!(events[0].3.as_deref().unwrap().contains(UNKNOWN_PROCESS_ID));
        assert_eq!(events[1].2.as_deref(), Some(format!("net:{REAL}").as_str()));

        let reads: Vec<i64> = conn
            .prepare("SELECT event_id FROM event_reads ORDER BY event_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(reads, [3]);

        let alert: String = conn
            .query_row("SELECT context_json FROM alerts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            alert,
            format!(r#"{{"context":{{"dedup_key":"r1|{UNKNOWN_PROCESS_ID}"}}}}"#)
        );
        let audit: Option<String> = conn
            .query_row("SELECT app_identity_id FROM actions_log", [], |row| {
                row.get(0)
            })
            .optional()
            .unwrap()
            .flatten();
        assert_eq!(audit.as_deref(), Some(UNKNOWN_PROCESS_ID));
    }
}
