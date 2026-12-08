-- Migration 0013: index probe_runs by start time alone.
--
-- 0002's idx_probe_runs_target leads with target_id, so the store-wide
-- retention delete of runs older than a cutoff could not use it and scanned
-- the whole table. This index lets that delete seek by started_unix_ms.
CREATE INDEX idx_probe_runs_started ON probe_runs(started_unix_ms);
