-- Migration 0016: alert state follows the saved alert.
--
-- `pairs_with_resolve` is 1 for an alert whose condition reports its own end
-- (a limit, a bandwidth limit, a target that is down) and 0 for a one-off.
-- `clear_quietly` is 1 when that end must not be notified.
ALTER TABLE alerts ADD COLUMN pairs_with_resolve INTEGER NOT NULL DEFAULT 0;
ALTER TABLE alerts ADD COLUMN clear_quietly INTEGER NOT NULL DEFAULT 0;

-- (1) What each earlier alert was about, told from the details its condition
-- records. `condition` is the part its dedup key now ends with; NULL keeps
-- the key. Rows with a missing or unreadable context count as one-offs.
CREATE TEMP TABLE alert_conditions (
    id INTEGER PRIMARY KEY,
    rule_id TEXT NOT NULL,
    dedup_key TEXT,
    condition TEXT,
    paired INTEGER NOT NULL
);

INSERT INTO alert_conditions (id, rule_id, dedup_key, condition, paired)
SELECT
    id,
    rule_id,
    dedup_key,
    CASE
        WHEN dedup_key = rule_id || '|' || target THEN
            CASE
                WHEN hop_ttl IS NOT NULL THEN 'hop'
                WHEN rtt_ms IS NOT NULL THEN 'latency'
                WHEN loss_pct IS NOT NULL THEN 'loss'
                WHEN consecutive_failures IS NOT NULL THEN 'down'
                WHEN summary LIKE '% now takes a different route (%' THEN 'path'
                WHEN summary LIKE '%every hop on the way is silent%' THEN 'silent'
            END
        WHEN package IS NOT NULL THEN
            CASE
                WHEN summary LIKE 'Installed package %' THEN 'installed'
                WHEN summary LIKE 'Updated package %' THEN 'updated'
                WHEN summary LIKE 'Removed package %' THEN 'uninstalled'
                WHEN summary LIKE 'Install failed: %' THEN 'failed'
            END
    END,
    rule_id NOT LIKE 'builtin:%' AND CASE
        WHEN dedup_key = rule_id THEN 1
        WHEN observed_bps IS NOT NULL THEN 1
        WHEN dedup_key = rule_id || '|' || target
            THEN consecutive_failures IS NOT NULL AND hop_ttl IS NULL
        ELSE 0
    END
FROM (
    SELECT
        id,
        rule_id,
        json_extract(context, '$.context.dedup_key') AS dedup_key,
        json_extract(context, '$.context.summary') AS summary,
        json_extract(context, '$.context.details.target') AS target,
        json_extract(context, '$.context.details.hop_ttl') AS hop_ttl,
        json_extract(context, '$.context.details.rtt_ms') AS rtt_ms,
        json_extract(context, '$.context.details.loss_pct') AS loss_pct,
        json_extract(context, '$.context.details.consecutive_failures') AS consecutive_failures,
        json_extract(context, '$.context.details.observed_bps') AS observed_bps,
        json_extract(context, '$.context.details.package') AS package
    FROM (
        SELECT
            id,
            rule_id,
            CASE WHEN json_valid(context_json) THEN context_json ELSE '{}' END AS context
        FROM alerts
    )
);

UPDATE alert_conditions SET dedup_key = dedup_key || '|' || condition
WHERE condition IS NOT NULL;

UPDATE alerts SET context_json = json_set(context_json, '$.context.dedup_key', c.dedup_key)
FROM alert_conditions AS c
WHERE c.id = alerts.id AND c.condition IS NOT NULL;

-- Whether a limit alert from an earlier release is still true is only known
-- at the next reading; most ended unnoticed while the agent was stopped.
UPDATE alerts SET pairs_with_resolve = 1, clear_quietly = (c.condition IS NULL)
FROM alert_conditions AS c
WHERE c.id = alerts.id AND c.paired = 1;

-- (2) One-offs nobody handled stayed Active for good. One that is still
-- snoozed stays, so its snooze can be cancelled.
UPDATE alerts SET resolved_at_unix_ms = fired_at_unix_ms
WHERE resolved_at_unix_ms IS NULL
  AND pairs_with_resolve = 0
  AND acknowledged_at_unix_ms IS NULL
  AND (snoozed_until_unix_ms IS NULL
       OR snoozed_until_unix_ms <= CAST(strftime('%s', 'now') AS INTEGER) * 1000);

-- (3) Each restart during a problem raised it again. Only the newest alert
-- of a condition stays open.
CREATE TEMP TABLE newest_open_alerts AS
SELECT c.rule_id AS rule_id, c.dedup_key AS dedup_key, MAX(a.id) AS id
FROM alerts AS a
JOIN alert_conditions AS c ON c.id = a.id
WHERE a.resolved_at_unix_ms IS NULL AND a.pairs_with_resolve = 1
GROUP BY c.rule_id, c.dedup_key;

UPDATE alerts SET resolved_at_unix_ms = MAX(
    alerts.fired_at_unix_ms,
    (SELECT n.fired_at_unix_ms FROM alerts AS n WHERE n.id = newest.id)
)
FROM alert_conditions AS c
JOIN newest_open_alerts AS newest
  ON newest.rule_id = c.rule_id AND newest.dedup_key = c.dedup_key
WHERE c.id = alerts.id
  AND alerts.id <> newest.id
  AND alerts.resolved_at_unix_ms IS NULL
  AND alerts.pairs_with_resolve = 1;

DROP TABLE newest_open_alerts;
DROP TABLE alert_conditions;
