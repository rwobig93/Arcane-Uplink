-- Initial schema. `PRAGMA auto_vacuum` MUST be the first statement executed
-- against a fresh database file, before any table is created, for
-- incremental vacuum to take effect without a subsequent full `VACUUM`
-- (see the retention job doc comment for why incremental vacuum is used).
PRAGMA auto_vacuum = INCREMENTAL;

-- Stable application identity, shared by every pillar/table that is
-- app/process-scoped. Kept intentionally generic (see doc comment on
-- `uplink_core::identity::AppIdentity`, which this table mirrors) so a
-- future enforcement feature can key off `id` without a schema break.
CREATE TABLE app_identity (
    id TEXT PRIMARY KEY,
    exe_path TEXT NOT NULL,
    file_hash TEXT,
    signer TEXT,
    windows_service TEXT,
    systemd_unit TEXT,
    cgroup_path TEXT,
    first_seen_unix_ms INTEGER NOT NULL,
    last_seen_unix_ms INTEGER NOT NULL
);

-- One row per distinct time series (a metric name, scoped to a pillar and
-- optionally an app identity for per-app series).
CREATE TABLE series_metadata (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pillar TEXT NOT NULL,
    app_identity_id TEXT REFERENCES app_identity(id),
    series_name TEXT NOT NULL,
    series_kind TEXT NOT NULL,
    unit TEXT,
    created_at_unix_ms INTEGER NOT NULL,
    UNIQUE (pillar, app_identity_id, series_name)
);

CREATE INDEX idx_series_metadata_app ON series_metadata(app_identity_id);

-- 1s-granularity raw samples. Retained 24h by the retention job.
-- `WITHOUT ROWID`, clustered by `(series_id, ts)`: the dominant read
-- pattern (`Store::metrics().query_series`) is "all samples for one series
-- across a time range", which this serves as a single contiguous index
-- range scan with no extra rowid indirection. (A plain rowid table plus a
-- separate covering index was measured as an alternative - see the
-- `bench_writer` benchmark's doc comment - and did not improve sustained
-- write throughput enough to justify the extra b-tree: the true bottleneck
-- was WAL checkpoint frequency and page-cache misses from this clustering,
-- not b-tree shape - see `uplink_store::schema::WAL_AUTOCHECKPOINT_PAGES`
-- and `WRITER_CACHE_SIZE_KIB`.)
CREATE TABLE samples_raw (
    series_id INTEGER NOT NULL REFERENCES series_metadata(id),
    ts_unix_ms INTEGER NOT NULL,
    value REAL NOT NULL,
    PRIMARY KEY (series_id, ts_unix_ms)
) WITHOUT ROWID;

-- 1-minute rollups computed from `samples_raw`. Retained 30d.
CREATE TABLE rollup_1m (
    series_id INTEGER NOT NULL REFERENCES series_metadata(id),
    bucket_start_unix_ms INTEGER NOT NULL,
    min_value REAL NOT NULL,
    max_value REAL NOT NULL,
    avg_value REAL NOT NULL,
    last_value REAL NOT NULL,
    PRIMARY KEY (series_id, bucket_start_unix_ms)
) WITHOUT ROWID;

-- 1-hour rollups computed from `rollup_1m`. Retained 1y.
CREATE TABLE rollup_1h (
    series_id INTEGER NOT NULL REFERENCES series_metadata(id),
    bucket_start_unix_ms INTEGER NOT NULL,
    min_value REAL NOT NULL,
    max_value REAL NOT NULL,
    avg_value REAL NOT NULL,
    last_value REAL NOT NULL,
    PRIMARY KEY (series_id, bucket_start_unix_ms)
) WITHOUT ROWID;

-- Install/update/uninstall lifecycle events.
CREATE TABLE installs_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_identity_id TEXT NOT NULL REFERENCES app_identity(id),
    event_type TEXT NOT NULL CHECK (event_type IN ('install', 'update', 'uninstall')),
    version TEXT,
    ts_unix_ms INTEGER NOT NULL,
    source TEXT
);

CREATE INDEX idx_installs_events_app ON installs_events(app_identity_id, ts_unix_ms);

-- Per-app network traffic aggregated per minute, per remote endpoint.
CREATE TABLE network_flows_1m (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_identity_id TEXT NOT NULL REFERENCES app_identity(id),
    bucket_start_unix_ms INTEGER NOT NULL,
    remote_ip TEXT,
    remote_host TEXT,
    remote_port INTEGER,
    proto TEXT NOT NULL,
    bytes_sent INTEGER NOT NULL DEFAULT 0,
    bytes_recv INTEGER NOT NULL DEFAULT 0,
    connection_count INTEGER NOT NULL DEFAULT 0,
    UNIQUE (app_identity_id, bucket_start_unix_ms, remote_ip, remote_port, proto)
);

CREATE INDEX idx_network_flows_1m_bucket ON network_flows_1m(bucket_start_unix_ms);

-- Scheduled reachability probe runs (ping/traceroute-style checks).
CREATE TABLE probe_results (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target TEXT NOT NULL,
    ts_unix_ms INTEGER NOT NULL,
    latency_ms REAL,
    success INTEGER NOT NULL,
    error_kind TEXT
);

CREATE INDEX idx_probe_results_target ON probe_results(target, ts_unix_ms);

-- Per-hop results for a probe run (traceroute-style), used for
-- drop/failing-hop detection.
CREATE TABLE hops (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    probe_result_id INTEGER NOT NULL REFERENCES probe_results(id) ON DELETE CASCADE,
    hop_index INTEGER NOT NULL,
    address TEXT,
    rtt_ms REAL,
    reachability TEXT NOT NULL
);

CREATE INDEX idx_hops_probe_result ON hops(probe_result_id, hop_index);

-- Alert lifecycle (firing/resolution). Rule evaluation itself is out of
-- scope for this crate (see item 1-3) - this table only stores the rows.
CREATE TABLE alerts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    rule_id TEXT NOT NULL,
    fired_at_unix_ms INTEGER NOT NULL,
    resolved_at_unix_ms INTEGER,
    severity TEXT NOT NULL,
    context_json TEXT
);

CREATE INDEX idx_alerts_fired_at ON alerts(fired_at_unix_ms);

-- Audit log for actions taken on behalf of the agent. Reserved for future
-- enforcement actions, but for the current monitoring + alerting scope only
-- notify-style actions (alert notifications) write here.
CREATE TABLE actions_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    app_identity_id TEXT REFERENCES app_identity(id),
    action_kind TEXT NOT NULL,
    fired_at_unix_ms INTEGER NOT NULL,
    context_json TEXT
);

CREATE INDEX idx_actions_log_fired_at ON actions_log(fired_at_unix_ms);
