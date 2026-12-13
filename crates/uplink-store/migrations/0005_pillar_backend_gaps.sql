-- Migration 0005: backend gaps for the network, installs and reachability pillars.
--
-- Convention (as 0003): unknown values are NULL, never 0.

-- (1) alerts: acknowledgement and snooze, orthogonal to fired/resolved.
ALTER TABLE alerts ADD COLUMN acknowledged_at_unix_ms INTEGER;
ALTER TABLE alerts ADD COLUMN acknowledged_by TEXT;
ALTER TABLE alerts ADD COLUMN snoozed_until_unix_ms INTEGER;

-- (2) reachability_events: every emitted event with its incident summary.
CREATE TABLE reachability_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id TEXT NOT NULL,
    ts_unix_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    summary TEXT NOT NULL,
    event_json TEXT NOT NULL
);

CREATE INDEX idx_reachability_events_ts ON reachability_events(ts_unix_ms);
CREATE INDEX idx_reachability_events_target ON reachability_events(target_id, ts_unix_ms);

-- (3) reliability_events: application crashes, hangs and installer failures.
-- A record id is unique per log, so re-reads of the same window are ignored.
CREATE TABLE reliability_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_unix_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    provider TEXT NOT NULL,
    source_record_id INTEGER NOT NULL,
    app_name TEXT NOT NULL,
    app_identity_id TEXT,
    details_json TEXT NOT NULL,
    UNIQUE (provider, source_record_id)
);

CREATE INDEX idx_reliability_events_ts ON reliability_events(ts_unix_ms);
