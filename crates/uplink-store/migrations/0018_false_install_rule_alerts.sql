-- Migration 0018: remove the false install failures that alert rules made by
-- the user raised.
--
-- These alerts come from the same misread Windows Installer status as the
-- rows migration 0017 repaired, but their context carries no reason, so they
-- are told apart by what is left on record.
--
-- Why the rule is safe:
-- - Only an install failure alert of a user rule is considered: its summary
--   starts with 'Install failed: ' and its dedup key is
--   '<rule id>|<package key>|failed'. Ids and keys are compared as plain
--   text, since both may hold '_', '%' or '|'. Anything unreadable stays.
-- - An alert fires at the time of the install event it reports. A genuine
--   failure recorded since 0017's fix has a failed history row of that
--   package, or an event, at that time, and either one keeps the alert.
--   No failure recorded before the fix was genuine.
-- - Retention can remove both records of a genuine failure and leave its
--   alert. Such an alert cannot be told from a false one and is removed.
-- - `alerts` ids are AUTOINCREMENT, so no id is reused. `actions_log` is the
--   audit trail and is left as it is.
DELETE FROM alerts
WHERE rule_id NOT LIKE 'builtin:%'
  AND CASE WHEN json_valid(context_json) THEN
          substr(json_extract(context_json, '$.context.summary'), 1, 16) = 'Install failed: '
          AND substr(json_extract(context_json, '$.context.dedup_key'), 1,
                     length(rule_id) + 1) = rule_id || '|'
          AND substr(json_extract(context_json, '$.context.dedup_key'), -7) = '|failed'
          AND NOT EXISTS (
              SELECT 1 FROM installs_events AS history
              WHERE history.change_kind = 'failed'
                AND history.ts_unix_ms = alerts.fired_at_unix_ms
                AND alerts.rule_id || '|' || history.package_key || '|failed'
                    = json_extract(alerts.context_json, '$.context.dedup_key'))
          AND NOT EXISTS (
              SELECT 1 FROM events
              WHERE events.kind = 'install_failed'
                AND events.ts_unix_ms = alerts.fired_at_unix_ms)
      END;
