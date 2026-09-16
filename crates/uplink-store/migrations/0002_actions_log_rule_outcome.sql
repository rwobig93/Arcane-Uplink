-- Migration 0002.
--
-- (1) actions_log: rule_id + outcome
-- -----------------------------------
-- Closes the contract gap documented in
-- `crates/uplink-agent/src/alerts/persistence.rs`'s module-level doc
-- comment: `uplink_proto::alerts::ActionLogEntry` has `rule_id:
-- Option<String>` and `outcome: ActionOutcome` (`uplink_core::action`,
-- variants `Succeeded` / `Failed { reason }`), but `actions_log` (0001) had
-- nowhere to put them, so `StoreAlertsPersistence` packed both into
-- `context_json` as a documented workaround.
--
-- `outcome` only needs to distinguish `Succeeded` from `Failed` at the
-- column/CHECK level - the `Failed` variant's `reason` string is free text,
-- not part of the fixed set the CHECK constrains, and continues to travel
-- in `context_json` (same place every other free-form per-row detail in
-- this schema lives - see `alerts.context_json`). `rule_id` is nullable
-- since not every dispatched action is tied to an alert rule.
--
-- `outcome` is added `NOT NULL DEFAULT 'succeeded'`: SQLite's `ALTER TABLE
-- ADD COLUMN` cannot add a `NOT NULL` column without a default, and rows
-- written before this migration existed have no recorded outcome to
-- backfill - 'succeeded' is the least-surprising default for the
-- notify-only actions this table has stored to date (see 0001's doc
-- comment on `actions_log`).
--
-- Note: this migration only adds the columns - it does not change
-- `AlertsRepo::log_action`/`NewActionLogEntry` to populate them, nor
-- `StoreAlertsPersistence` to stop packing `rule_id`/`outcome` into
-- `context_json`. `persistence.rs` lives in `uplink-agent`, out of this
-- item's ownership; wiring it to write these columns directly is the
-- "small repo change" its doc comment already calls out as a follow-up.
ALTER TABLE actions_log ADD COLUMN rule_id TEXT;
ALTER TABLE actions_log ADD COLUMN outcome TEXT NOT NULL DEFAULT 'succeeded' CHECK (outcome IN ('succeeded', 'failed'));

CREATE INDEX idx_actions_log_rule_fired ON actions_log(rule_id, fired_at_unix_ms);

-- (2) Reachability: probe_results/hops naming + shape
-- -----------------------------------------------------
-- Naming decision: 0001 named these tables `probe_results` / `hops`, keyed
-- by a raw `target` string and a single `ts_unix_ms`. The reachability
-- pillar's actual contracts - `uplink_proto::reachability::ProbeRun` and
-- `crates/uplink-collectors/src/reachability/common/persist.rs`'s
-- `ProbePersistence` trait (`record_run(&ProbeRun)`, `query_runs(target_id:
-- &str, ...)`) - speak in terms of a `ProbeRun` keyed by a stable
-- `target_id` (the configured `Target::id`, not a raw host string), with
-- distinct `started_unix_ms`/`finished_unix_ms`. `persist.rs`'s own doc
-- comment already forward-references "2-6's additive `probe_runs`/`hops`
-- migration". This migration renames to match that contract:
--   probe_results          -> probe_runs
--   probe_results.target   -> probe_runs.target_id
--   probe_results.ts_unix_ms -> probe_runs.started_unix_ms (+ new
--                                probe_runs.finished_unix_ms)
--   hops.probe_result_id   -> hops.probe_run_id
-- `hops` itself keeps its name - it already matched.
--
-- Shape decision: `ProbeRun`/`HopStat` carry substantially more detail than
-- `probe_runs`/`hops` modelled (protocol, mode, a full ping summary of
-- sent/received/loss/rtt-min/avg/max/jitter, and per-hop
-- sent/received/loss/rtt/jitter plus optional rDNS/ASN/country
-- enrichment). No `StoreProbePersistence` implementation exists yet to
-- consume individual columns - `ProbePersistence` is only implemented by
-- in-memory test doubles today (`crates/uplink-collectors/tests/
-- reachability_service.rs`, `reachability_lab.rs`) pending a later
-- integration step. Rather than committing to a large, speculative
-- column-per-field layout ahead of that step, this migration keeps the
-- existing queryable summary columns (`latency_ms`, `success`,
-- `error_kind` on `probe_runs`; `rtt_ms`, `reachability` on `hops`) and
-- adds one `details_json` column to each table - the same "queryable
-- summary columns + opaque JSON for the rest" split already used by
-- `alerts.context_json` / `actions_log.context_json` - so a future
-- `StoreProbePersistence` can round-trip the full `ProbeRun`/`HopStat`
-- shape losslessly. Widening `details_json`'s contents into typed columns
-- is a natural follow-up once that integration step reveals real query
-- needs (e.g. filtering runs by protocol, or hops by loss percentage).
ALTER TABLE probe_results RENAME TO probe_runs;
ALTER TABLE probe_runs RENAME COLUMN target TO target_id;
ALTER TABLE probe_runs RENAME COLUMN ts_unix_ms TO started_unix_ms;
ALTER TABLE probe_runs ADD COLUMN finished_unix_ms INTEGER;
ALTER TABLE probe_runs ADD COLUMN details_json TEXT;

ALTER TABLE hops RENAME COLUMN probe_result_id TO probe_run_id;
ALTER TABLE hops ADD COLUMN details_json TEXT;

-- SQLite auto-updates the *definitions* of indexes on a renamed
-- table/column, but not their names - recreated here so the names stay
-- readable rather than permanently referencing the pre-0002 table/column
-- names.
DROP INDEX idx_probe_results_target;
CREATE INDEX idx_probe_runs_target ON probe_runs(target_id, started_unix_ms);

DROP INDEX idx_hops_probe_result;
CREATE INDEX idx_hops_probe_run ON hops(probe_run_id, hop_index);
