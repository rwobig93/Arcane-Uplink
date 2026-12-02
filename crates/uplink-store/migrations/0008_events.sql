-- Migration 0008: unified event log, per-user read state and the device
-- baseline.
--
-- Events are machine-wide. `criticality` is 0 = Log, 1 = Event, 2 = Alert;
-- only rows at 1 or above can be unread. `id` is AUTOINCREMENT so an id is
-- never reused after retention deletes rows: read watermarks compare ids,
-- and a reused id at or below a user's watermark would arrive already read.
CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_unix_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    criticality INTEGER NOT NULL CHECK (criticality IN (0, 1, 2)),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    details TEXT,
    source_ref TEXT,
    dedup_key TEXT
);

CREATE INDEX idx_events_ts ON events(ts_unix_ms);
CREATE INDEX idx_events_kind ON events(kind, ts_unix_ms);
CREATE INDEX idx_events_criticality ON events(criticality, id);
-- Not unique: the same key may recur once its dedup window has passed.
CREATE INDEX idx_events_dedup ON events(dedup_key, ts_unix_ms) WHERE dedup_key IS NOT NULL;

-- Per-user watermark: every event with `id <= up_to_id` is read for that
-- user. Kept when the events it covers are pruned.
CREATE TABLE event_read_marks (
    user_key TEXT PRIMARY KEY,
    up_to_id INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);

-- Single reads above the user's watermark. No foreign key: a mark for an
-- event deleted by retention must not fail the writer's shared batch, so
-- orphans are removed by the events prune instead.
CREATE TABLE event_reads (
    user_key TEXT NOT NULL,
    event_id INTEGER NOT NULL,
    read_at_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (user_key, event_id)
) WITHOUT ROWID;

-- Devices and hardware last seen on this machine, diffed against the
-- current inventory to raise device and hardware change events.
CREATE TABLE device_baseline (
    device_id TEXT PRIMARY KEY,
    class TEXT NOT NULL,
    name TEXT NOT NULL,
    details TEXT,
    first_seen_unix_ms INTEGER NOT NULL,
    last_seen_unix_ms INTEGER NOT NULL,
    present INTEGER NOT NULL
);
