-- Migration 0014: the explanation behind each incident that blames a hop.
--
-- One row per (target, kind, ts) - the same triple that names an incident in
-- reachability_events and in incident reports. There is deliberately no
-- foreign key to reachability_events: its ids are autoincrement and the two
-- tables are pruned on the same schedule instead. Incidents recorded before
-- this migration simply have no row here.
CREATE TABLE reachability_incident_analysis (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    ts_unix_ms INTEGER NOT NULL,
    cause_ttl INTEGER NOT NULL,
    cause_address TEXT,
    cause_asn INTEGER,
    basis TEXT NOT NULL,
    analysis_json TEXT NOT NULL,
    UNIQUE (target_id, kind, ts_unix_ms)
);

CREATE INDEX idx_incident_analysis_address
    ON reachability_incident_analysis (cause_address, ts_unix_ms);
CREATE INDEX idx_incident_analysis_hop
    ON reachability_incident_analysis (target_id, cause_ttl, ts_unix_ms);
