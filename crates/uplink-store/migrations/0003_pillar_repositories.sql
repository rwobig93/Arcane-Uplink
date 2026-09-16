-- Migration 0003: storage every pillar repository needs (item 2-12).
--
-- Convention: unknown or degraded values are NULL, never 0. Columns hold
-- anything a UI filters or charts on, plus every floating-point value
-- (REAL round-trips bit-exact; JSON text does not guarantee that).
-- `*_json` columns hold the remaining strings/integers/flags.

-- (1) settings: opaque per-key values (e.g. MessagePack or JSON bytes).
CREATE TABLE settings (
    key TEXT PRIMARY KEY,
    value BLOB NOT NULL,
    updated_at_unix_ms INTEGER NOT NULL
);

-- (2) installs_events: rebuilt. 0001's shape required an app identity,
-- only allowed install/update/uninstall and had no package, precision or
-- detecting-source columns. Nothing references this table, so a
-- create/copy/drop/rename rebuild is safe. Pre-0003 rows are copied with
-- their app identity id standing in for the unknown package name/key,
-- `detected` precision and `unknown` for a NULL source.
CREATE TABLE installs_events_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_unix_ms INTEGER NOT NULL,
    change_kind TEXT NOT NULL CHECK (change_kind IN ('installed', 'updated', 'uninstalled', 'failed')),
    precision TEXT NOT NULL CHECK (precision IN ('exact', 'detected', 'approximate_at_startup')),
    detected_by TEXT NOT NULL,
    source TEXT NOT NULL,
    package_key TEXT NOT NULL,
    name TEXT NOT NULL,
    version TEXT,
    app_identity_id TEXT,
    from_version TEXT,
    failure_reason TEXT,
    package_json TEXT
);

INSERT INTO installs_events_new
    (id, ts_unix_ms, change_kind, precision, detected_by, source, package_key, name, version, app_identity_id)
SELECT
    id,
    ts_unix_ms,
    CASE event_type WHEN 'install' THEN 'installed' WHEN 'update' THEN 'updated' ELSE 'uninstalled' END,
    'detected',
    COALESCE(source, 'unknown'),
    COALESCE(source, 'unknown'),
    'app:' || app_identity_id,
    app_identity_id,
    version,
    app_identity_id
FROM installs_events;

DROP TABLE installs_events;
ALTER TABLE installs_events_new RENAME TO installs_events;

CREATE INDEX idx_installs_events_ts ON installs_events(ts_unix_ms);
CREATE INDEX idx_installs_events_source ON installs_events(source, ts_unix_ms);
CREATE INDEX idx_installs_events_app ON installs_events(app_identity_id, ts_unix_ms);

-- Last persisted inventory per scanning source, in saved order.
CREATE TABLE install_inventory (
    scan_source TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    package_key TEXT NOT NULL,
    name TEXT NOT NULL,
    version TEXT,
    source TEXT NOT NULL,
    app_identity_id TEXT,
    package_json TEXT NOT NULL,
    PRIMARY KEY (scan_source, ordinal)
) WITHOUT ROWID;

-- Per-source incremental read cursors (log offsets, transaction ids).
CREATE TABLE install_cursors (
    source TEXT PRIMARY KEY,
    cursor TEXT NOT NULL
);

-- (3) network_flows_1m: rebuilt so byte counts are nullable (degraded
-- collectors cannot count bytes) and the DNS host source is kept. Nothing
-- references this table. Pre-0003 rows keep their stored counts.
CREATE TABLE network_flows_1m_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_identity_id TEXT NOT NULL REFERENCES app_identity(id),
    bucket_start_unix_ms INTEGER NOT NULL,
    remote_ip TEXT,
    remote_host TEXT,
    remote_host_source TEXT,
    remote_port INTEGER,
    proto TEXT NOT NULL,
    bytes_sent INTEGER,
    bytes_recv INTEGER,
    connection_count INTEGER NOT NULL DEFAULT 0,
    UNIQUE (app_identity_id, bucket_start_unix_ms, remote_ip, remote_port, proto)
);

INSERT INTO network_flows_1m_new
    (id, app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_port, proto, bytes_sent, bytes_recv, connection_count)
SELECT id, app_identity_id, bucket_start_unix_ms, remote_ip, remote_host, remote_port, proto, bytes_sent, bytes_recv, connection_count
FROM network_flows_1m;

DROP TABLE network_flows_1m;
ALTER TABLE network_flows_1m_new RENAME TO network_flows_1m;

CREATE INDEX idx_network_flows_1m_bucket ON network_flows_1m(bucket_start_unix_ms);
CREATE INDEX idx_network_flows_1m_app ON network_flows_1m(app_identity_id, bucket_start_unix_ms);

-- (4) probe_runs / hops: full ProbeRun/HopStat round trip. Existing columns
-- keep their meaning: probe_runs.latency_ms = ping rtt avg, success =
-- destination reached, error_kind = failure kind; hops.hop_index = ttl,
-- rtt_ms = rtt avg, reachability = derived from received replies.
-- New columns hold the remaining floats, loss and ASN; `details_json`
-- holds the rest. Runs with NULL loss_pct predate 0003 and lack the
-- details a full run needs.
ALTER TABLE probe_runs ADD COLUMN loss_pct REAL;
ALTER TABLE probe_runs ADD COLUMN rtt_min_ms REAL;
ALTER TABLE probe_runs ADD COLUMN rtt_max_ms REAL;
ALTER TABLE probe_runs ADD COLUMN jitter_ms REAL;

ALTER TABLE hops ADD COLUMN loss_pct REAL;
ALTER TABLE hops ADD COLUMN rtt_min_ms REAL;
ALTER TABLE hops ADD COLUMN rtt_max_ms REAL;
ALTER TABLE hops ADD COLUMN jitter_ms REAL;
ALTER TABLE hops ADD COLUMN asn INTEGER;

-- (5) actions_log: `ActionOutcome::Failed { reason }` gets its own column
-- so the outcome round-trips without parsing caller-owned context_json.
ALTER TABLE actions_log ADD COLUMN failure_reason TEXT;
