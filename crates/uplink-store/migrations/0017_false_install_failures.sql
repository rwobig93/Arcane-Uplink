-- Migration 0017: undo the install failures that were never real.
--
-- Earlier releases read the padding value of the Windows Installer status
-- events as the status, so every MSI install, update or removal they matched
-- was stored as failed with the reason 'MSI installer error (NULL)'.
--
-- Why the rules are safe:
-- - Only that exact text identifies a row. No other code writes '(NULL)' and
--   a real failure names a number or another reason, so it stays untouched.
-- - Each of these rows came from a change seen in the registry. The newest one
--   of a package that is still in the inventory can only be its install or
--   update, so it is kept as installed. The others are deleted: a package that
--   is gone was removed, or upgraded to a version with another product code,
--   and the row does not say which.
-- - `alerts`, `events` and `installs_events` ids are AUTOINCREMENT, so no id
--   is reused: read watermarks and `actions_log` entries naming a deleted row
--   cannot come to mean another one. `actions_log` is the audit trail and has
--   no foreign key to these tables; it is left as it is.

-- (1) Software history.
CREATE TEMP TABLE newest_install_events AS
SELECT id
FROM (
    SELECT id, ROW_NUMBER() OVER (
        PARTITION BY package_key ORDER BY ts_unix_ms DESC, id DESC
    ) AS position
    FROM installs_events
)
WHERE position = 1;

UPDATE installs_events SET
    change_kind = 'installed',
    failure_reason = NULL
WHERE change_kind = 'failed'
  AND failure_reason = 'MSI installer error (NULL)'
  AND id IN (SELECT id FROM newest_install_events)
  AND package_key IN (SELECT package_key FROM install_inventory);

DELETE FROM installs_events
WHERE change_kind = 'failed' AND failure_reason = 'MSI installer error (NULL)';

-- (2) The built-in alerts of those failures, including ones whose event
-- retention already removed.
CREATE TEMP TABLE false_install_events AS
SELECT id FROM events
WHERE kind = 'install_failed' AND instr(summary, 'MSI installer error (NULL)') > 0;

DELETE FROM alerts
WHERE rule_id = 'builtin:events:install_failed'
  AND CASE WHEN json_valid(context_json) THEN
          json_extract(context_json, '$.context.dedup_key') IN
              (SELECT 'builtin:events:install_failed:' || id FROM false_install_events)
          OR instr(json_extract(context_json, '$.context.summary'),
                   'MSI installer error (NULL)') > 0
      END;

-- (3) The event log.
DELETE FROM event_reads WHERE event_id IN (SELECT id FROM false_install_events);
DELETE FROM events WHERE id IN (SELECT id FROM false_install_events);

DROP TABLE false_install_events;
DROP TABLE newest_install_events;
