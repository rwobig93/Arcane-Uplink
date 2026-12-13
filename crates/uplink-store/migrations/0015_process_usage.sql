-- Migration 0015: per-app usage history (CPU, memory, I/O).
--
-- `process_apps` names the apps (rows 1 and 2 are the reserved Other and
-- Total series). The three usage tables hold the top apps plus Other and
-- Total per bucket at 10 s, 1 minute and 1 hour granularity; `metric` is
-- 0 CPU percent of the machine, 1 memory bytes, 2 I/O bytes per second.
CREATE TABLE process_apps (
    id INTEGER PRIMARY KEY,
    app_key TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    kind TEXT NOT NULL,
    exe_path TEXT,
    service TEXT,
    last_seen_unix_ms INTEGER NOT NULL
);

INSERT INTO process_apps (id, app_key, label, kind, last_seen_unix_ms) VALUES
    (1, '__other', 'Other', 'other', 0),
    (2, '__total', 'Total', 'total', 0);

CREATE TABLE process_usage_10s (
    metric INTEGER NOT NULL,
    bucket_start_unix_ms INTEGER NOT NULL,
    app_id INTEGER NOT NULL REFERENCES process_apps(id),
    avg_value REAL NOT NULL,
    max_value REAL NOT NULL,
    PRIMARY KEY (metric, bucket_start_unix_ms, app_id)
) WITHOUT ROWID;

CREATE TABLE process_usage_1m (
    metric INTEGER NOT NULL,
    bucket_start_unix_ms INTEGER NOT NULL,
    app_id INTEGER NOT NULL REFERENCES process_apps(id),
    avg_value REAL NOT NULL,
    max_value REAL NOT NULL,
    PRIMARY KEY (metric, bucket_start_unix_ms, app_id)
) WITHOUT ROWID;

CREATE TABLE process_usage_1h (
    metric INTEGER NOT NULL,
    bucket_start_unix_ms INTEGER NOT NULL,
    app_id INTEGER NOT NULL REFERENCES process_apps(id),
    avg_value REAL NOT NULL,
    max_value REAL NOT NULL,
    PRIMARY KEY (metric, bucket_start_unix_ms, app_id)
) WITHOUT ROWID;
