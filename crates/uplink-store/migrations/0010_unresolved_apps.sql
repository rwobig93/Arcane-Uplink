-- Migration 0010: merge per-pid placeholder app identities into one shared
-- unknown-process identity.
--
-- A process whose image path could not be read used to get its own identity
-- with exe_path 'unresolved:pid=<pid>', and each one was announced as a new
-- network app. Such processes now share one identity: exe_path 'unresolved',
-- id 'app-6fd57f9b19c62093' (`uplink_core::identity::UNKNOWN_PROCESS_ID`,
-- which a test pins to `AppIdentity::derive_id("unresolved")`).
--
-- Every reference to a placeholder id is moved to the shared id; their
-- "new network app" events are deleted (event ids are never reused, so read
-- watermarks stay valid); the placeholders are then deleted unless some
-- reference could not be moved.

CREATE TEMP TABLE unresolved_ids (id TEXT PRIMARY KEY);
INSERT INTO unresolved_ids (id)
SELECT id FROM app_identity WHERE exe_path LIKE 'unresolved:pid=%';

-- (1) The shared identity, spanning every merged sighting.
INSERT INTO app_identity (id, exe_path, first_seen_unix_ms, last_seen_unix_ms)
SELECT 'app-6fd57f9b19c62093', 'unresolved', MIN(first_seen_unix_ms), MAX(last_seen_unix_ms)
FROM app_identity
WHERE id IN (SELECT id FROM unresolved_ids)
HAVING COUNT(*) > 0
ON CONFLICT(id) DO UPDATE SET
    first_seen_unix_ms = MIN(first_seen_unix_ms, excluded.first_seen_unix_ms),
    last_seen_unix_ms = MAX(last_seen_unix_ms, excluded.last_seen_unix_ms);

-- (2) network_flows_1m: one row per (bucket, remote_ip, remote_port, proto)
-- under the shared id. Byte counts sum the known values and stay NULL when
-- none is known (as `NetworkRepo::accumulate` does); host and enrichment
-- columns keep a known value over NULL. Rows of one group share the remote
-- endpoint, so their host and enrichment values agree in practice.
CREATE TEMP TABLE unresolved_flows AS
SELECT
    MIN(id) AS first_id,
    bucket_start_unix_ms,
    remote_ip,
    MAX(remote_host) AS remote_host,
    MAX(remote_host_source) AS remote_host_source,
    remote_port,
    proto,
    SUM(bytes_sent) AS bytes_sent,
    SUM(bytes_recv) AS bytes_recv,
    SUM(connection_count) AS connection_count,
    MAX(remote_country_code) AS remote_country_code,
    MAX(remote_asn) AS remote_asn,
    MAX(remote_enrichment_json) AS remote_enrichment_json
FROM network_flows_1m
WHERE app_identity_id IN (SELECT id FROM unresolved_ids)
   OR app_identity_id = 'app-6fd57f9b19c62093'
GROUP BY bucket_start_unix_ms, remote_ip, remote_port, proto;

DELETE FROM network_flows_1m
WHERE app_identity_id IN (SELECT id FROM unresolved_ids)
   OR app_identity_id = 'app-6fd57f9b19c62093';

INSERT INTO network_flows_1m
    (app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_host_source,
     remote_port, proto, bytes_sent, bytes_recv, connection_count,
     remote_country_code, remote_asn, remote_enrichment_json)
SELECT
    'app-6fd57f9b19c62093', bucket_start_unix_ms, remote_ip, remote_host, remote_host_source,
    remote_port, proto, bytes_sent, bytes_recv, connection_count,
    remote_country_code, remote_asn, remote_enrichment_json
FROM unresolved_flows
ORDER BY first_id;

-- (3) Other app id columns. series_metadata is left alone: moving a series
-- can collide with its UNIQUE key, and an identity it still references is
-- kept below.
UPDATE actions_log SET app_identity_id = 'app-6fd57f9b19c62093'
WHERE app_identity_id IN (SELECT id FROM unresolved_ids);
UPDATE installs_events SET app_identity_id = 'app-6fd57f9b19c62093'
WHERE app_identity_id IN (SELECT id FROM unresolved_ids);
UPDATE install_inventory SET app_identity_id = 'app-6fd57f9b19c62093'
WHERE app_identity_id IN (SELECT id FROM unresolved_ids);
UPDATE reliability_events SET app_identity_id = 'app-6fd57f9b19c62093'
WHERE app_identity_id IN (SELECT id FROM unresolved_ids);

-- (4) Ids embedded in alert and audit context JSON (alert dedup keys carry
-- the app id). Ids are fixed-length 'app-' + 16 hex digits, so a plain text
-- replace cannot hit anything else.
UPDATE alerts SET context_json = REPLACE(context_json, u.id, 'app-6fd57f9b19c62093')
FROM unresolved_ids AS u
WHERE instr(alerts.context_json, u.id) > 0;
UPDATE actions_log SET context_json = REPLACE(context_json, u.id, 'app-6fd57f9b19c62093')
FROM unresolved_ids AS u
WHERE instr(actions_log.context_json, u.id) > 0;

-- (5) events: `source_ref` is the JSON of `SourceRef`, e.g.
-- {"NetworkApp":{"app_identity_id":"app-..."}}.
CREATE TEMP TABLE unresolved_event_refs AS
SELECT e.id AS event_id, e.kind AS kind, u.id AS app_id
FROM events AS e
JOIN unresolved_ids AS u
  ON u.id = CASE WHEN json_valid(e.source_ref)
                 THEN json_extract(e.source_ref, '$.NetworkApp.app_identity_id') END
WHERE e.source_ref LIKE '{"NetworkApp":%';

DELETE FROM event_reads
WHERE event_id IN (SELECT event_id FROM unresolved_event_refs WHERE kind = 'network_first_seen');
DELETE FROM events
WHERE id IN (SELECT event_id FROM unresolved_event_refs WHERE kind = 'network_first_seen');

UPDATE events SET
    source_ref = REPLACE(source_ref, r.app_id, 'app-6fd57f9b19c62093'),
    dedup_key = REPLACE(dedup_key, r.app_id, 'app-6fd57f9b19c62093'),
    fields = REPLACE(fields, r.app_id, 'app-6fd57f9b19c62093')
FROM unresolved_event_refs AS r
WHERE events.id = r.event_id;

-- (6) The placeholders themselves.
DELETE FROM app_identity
WHERE id IN (SELECT id FROM unresolved_ids)
  AND NOT EXISTS (SELECT 1 FROM series_metadata AS s WHERE s.app_identity_id = app_identity.id)
  AND NOT EXISTS (SELECT 1 FROM actions_log AS a WHERE a.app_identity_id = app_identity.id)
  AND NOT EXISTS (SELECT 1 FROM network_flows_1m AS f WHERE f.app_identity_id = app_identity.id);

DROP TABLE unresolved_event_refs;
DROP TABLE unresolved_flows;
DROP TABLE unresolved_ids;
