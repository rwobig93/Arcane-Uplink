-- Migration 0011: four event criticality levels.
--
-- `criticality` becomes 0 = Log, 1 = Event, 2 = Notify, 3 = Alert. Before,
-- 1 = Event also meant a desktop notification and 2 = Alert, so existing rows
-- map 1 -> 2 (Notify) and 2 -> 3 (Alert); Log stays 0. Rows at 1 or above
-- still track read state, so read marks keep their meaning.
--
-- SQLite cannot change a CHECK constraint in place, so the table is rebuilt
-- with every column from 0008 and 0009 and the 0008 indexes. Ids are copied
-- unchanged, and the AUTOINCREMENT high-water mark is carried over: the
-- highest id ever handed out may belong to a row that retention or 0010
-- already deleted, and an id must never be reused (read watermarks compare
-- ids).

CREATE TABLE events_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_unix_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    criticality INTEGER NOT NULL CHECK (criticality IN (0, 1, 2, 3)),
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    details TEXT,
    source_ref TEXT,
    dedup_key TEXT,
    fields TEXT,
    path TEXT
);

INSERT INTO events_new
    (id, ts_unix_ms, kind, criticality, title, summary, details, source_ref, dedup_key, fields, path)
SELECT
    id, ts_unix_ms, kind,
    CASE criticality WHEN 2 THEN 3 WHEN 1 THEN 2 ELSE 0 END,
    title, summary, details, source_ref, dedup_key, fields, path
FROM events;

DELETE FROM sqlite_sequence WHERE name = 'events_new';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'events_new', seq FROM sqlite_sequence WHERE name = 'events';

DROP TABLE events;
ALTER TABLE events_new RENAME TO events;

CREATE INDEX idx_events_ts ON events(ts_unix_ms);
CREATE INDEX idx_events_kind ON events(kind, ts_unix_ms);
CREATE INDEX idx_events_criticality ON events(criticality, id);
-- Not unique: the same key may recur once its dedup window has passed.
CREATE INDEX idx_events_dedup ON events(dedup_key, ts_unix_ms) WHERE dedup_key IS NOT NULL;
