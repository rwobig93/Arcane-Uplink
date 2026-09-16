-- Migration 0004: one series_metadata row per (pillar, app identity, name).
--
-- 0001's UNIQUE (pillar, app_identity_id, series_name) treats NULL app
-- identities as distinct, so every upsert of a pillar-wide series inserted
-- a new row. Duplicates collapse onto the lowest id; their samples and
-- rollups move to it, and on a timestamp collision the kept series' value
-- wins. IFNULL(.., -1) is collision-free: -1 is an INTEGER and identity ids
-- are TEXT, which SQLite never compares equal.

CREATE TEMP TABLE series_remap AS
SELECT s.id AS old_id, k.keep_id AS new_id
FROM series_metadata s
JOIN (
    SELECT pillar, IFNULL(app_identity_id, -1) AS app, series_name, MIN(id) AS keep_id
    FROM series_metadata
    GROUP BY pillar, IFNULL(app_identity_id, -1), series_name
) k ON s.pillar = k.pillar AND IFNULL(s.app_identity_id, -1) = k.app AND s.series_name = k.series_name
WHERE s.id <> k.keep_id;

UPDATE OR IGNORE samples_raw
SET series_id = (SELECT new_id FROM series_remap WHERE old_id = samples_raw.series_id)
WHERE series_id IN (SELECT old_id FROM series_remap);
DELETE FROM samples_raw WHERE series_id IN (SELECT old_id FROM series_remap);

UPDATE OR IGNORE rollup_1m
SET series_id = (SELECT new_id FROM series_remap WHERE old_id = rollup_1m.series_id)
WHERE series_id IN (SELECT old_id FROM series_remap);
DELETE FROM rollup_1m WHERE series_id IN (SELECT old_id FROM series_remap);

UPDATE OR IGNORE rollup_1h
SET series_id = (SELECT new_id FROM series_remap WHERE old_id = rollup_1h.series_id)
WHERE series_id IN (SELECT old_id FROM series_remap);
DELETE FROM rollup_1h WHERE series_id IN (SELECT old_id FROM series_remap);

DELETE FROM series_metadata WHERE id IN (SELECT old_id FROM series_remap);
DROP TABLE series_remap;

CREATE UNIQUE INDEX idx_series_metadata_identity
    ON series_metadata(pillar, IFNULL(app_identity_id, -1), series_name);
