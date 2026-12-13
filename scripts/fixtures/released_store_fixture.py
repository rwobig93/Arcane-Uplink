"""Turns a store.db written by a released agent into an upgrade fixture.

Run the released agent once on a scratch data directory first (see
crates/uplink-store/tests/fixtures/released/README.md), stop it, then:

	uv run --no-project python -I scripts/fixtures/released_store_fixture.py <data-dir>/store.db <release-tag> <out.db>

The script copies the database (checkpointed, journal mode DELETE), seeds the
rows a short run cannot produce using only that release's own schema, thins
bulky metric, flow and inventory rows and replaces remote addresses with a
documentation range. The source database is never modified.
"""

# region Imports

# Python native packages
import argparse
import ipaddress
import json
import sqlite3
import sys
from dataclasses import dataclass
from pathlib import Path

# endregion

# region Globals

SEED_TS_MS = 1_765_620_000_000
USER_KEY = "S-1-5-21-1000"

# endregion

# region Classes


@dataclass
class ReleasedStoreFixture:
	"""One released store.db copied into a small, host-neutral fixture."""

	source: Path
	release: str
	out: Path

	def build(self) -> None:
		self.__copy()
		conn = sqlite3.connect(self.out)
		try:
			self.__seed(conn)
			self.__thin(conn)
			conn.commit()
			conn.execute("VACUUM")
		finally:
			conn.close()

	def __copy(self) -> None:
		if self.out.exists():
			self.out.unlink()
		source = sqlite3.connect(f"file:{self.source.as_posix()}?mode=ro", uri=True)
		try:
			source.execute(f"VACUUM INTO '{self.out.as_posix()}'")
		finally:
			source.close()
		conn = sqlite3.connect(self.out)
		conn.execute("PRAGMA journal_mode=DELETE")
		conn.close()

	def __seed(self, conn: sqlite3.Connection) -> None:
		ts = SEED_TS_MS
		conn.executemany(
			"INSERT INTO alerts (rule_id, fired_at_unix_ms, resolved_at_unix_ms, severity, context_json) VALUES (?, ?, ?, ?, ?)",
			[
				("cpu-high", ts, ts + 60_000, "warning", '{"value":97.5}'),
				("disk-low", ts + 5_000, None, "critical", '{"value":2.1}'),
			],
		)
		conn.execute(
			"INSERT INTO actions_log (app_identity_id, action_kind, fired_at_unix_ms, context_json, rule_id, outcome) VALUES (?, ?, ?, ?, ?, ?)",
			("exe:c:/tools/demo.exe", "notify", ts + 1_000, '{"channel":"desktop"}', "cpu-high", "succeeded"),
		)
		for index, success in enumerate((1, 0)):
			started = ts + index * 30_000
			run = conn.execute(
				"INSERT INTO probe_runs (target_id, started_unix_ms, finished_unix_ms, latency_ms, success, error_kind, loss_pct, rtt_min_ms, rtt_max_ms, jitter_ms)"
				" VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
				("gateway", started, started + 900, 4.2 if success else None, success, None if success else "timeout", 0.0 if success else 100.0, 3.9, 4.8, 0.3),
			).lastrowid
			hops = [(1, "192.168.1.1", 1.1, None)] + ([(2, "203.0.113.9", 4.2, 64500)] if success else [])
			conn.executemany(
				"INSERT INTO hops (probe_run_id, hop_index, address, rtt_ms, reachability, loss_pct, asn) VALUES (?, ?, ?, ?, 'reached', 0.0, ?)",
				[(run, hop_index, address, rtt, asn) for hop_index, address, rtt, asn in hops],
			)
		conn.execute(
			"INSERT INTO reachability_events (target_id, ts_unix_ms, kind, summary, event_json) VALUES (?, ?, ?, ?, ?)",
			("gateway", ts + 30_000, "outage_started", "Gateway stopped answering", '{"kind":"outage_started"}'),
		)
		# 0.1.0 (protocol 1) stored criticality 1 = Event and 2 = Alert; 0.5.0 stores 0..3.
		alert_level = 2 if self.release == "v0.1.0" else 3
		conn.execute(
			"INSERT INTO events (ts_unix_ms, kind, criticality, title, summary, source_ref, dedup_key) VALUES (?, ?, ?, ?, ?, ?, ?)",
			(ts + 30_000, "reachability_incident", alert_level, "Gateway unreachable", "No reply for 30 s", '{"ReachabilityTarget":{"target_id":"gateway"}}', "reach:gateway"),
		)
		if self.release == "v0.1.0":
			conn.execute(
				"INSERT INTO events (ts_unix_ms, kind, criticality, title, summary) VALUES (?, ?, ?, ?, ?)",
				(ts + 2_000, "alert_fired", 2, "CPU high", "CPU above 95% for 1 min"),
			)
		top = conn.execute("SELECT max(id) FROM events").fetchone()[0]
		conn.execute("INSERT INTO event_read_marks (user_key, up_to_id, updated_unix_ms) VALUES (?, ?, ?)", (USER_KEY, top - 2, ts + 40_000))
		conn.execute("INSERT INTO event_reads (user_key, event_id, read_at_unix_ms) VALUES (?, ?, ?)", (USER_KEY, top, ts + 41_000))

	def __thin(self, conn: sqlite3.Connection) -> None:
		conn.execute("DELETE FROM samples_raw WHERE ts_unix_ms > (SELECT ts_unix_ms FROM samples_raw ORDER BY ts_unix_ms LIMIT 1 OFFSET 300)")
		conn.execute("DELETE FROM network_flows_1m WHERE id NOT IN (SELECT id FROM network_flows_1m ORDER BY id LIMIT 40)")
		conn.execute("DELETE FROM install_inventory WHERE ordinal >= 20")
		conn.execute("DELETE FROM installs_events WHERE id NOT IN (SELECT id FROM installs_events ORDER BY id LIMIT 30)")
		conn.execute("DELETE FROM reliability_events WHERE id NOT IN (SELECT id FROM reliability_events ORDER BY id LIMIT 20)")
		self.__hide_remote_addresses(conn)

	def __hide_remote_addresses(self, conn: sqlite3.Connection) -> None:
		"""Replaces every remote address the run recorded with one from the documentation ranges."""
		seen = {row[0] for row in conn.execute("SELECT DISTINCT remote_ip FROM network_flows_1m WHERE remote_ip IS NOT NULL")}
		for (fields,) in conn.execute("SELECT fields FROM events WHERE fields IS NOT NULL"):
			seen.update(field["value"] for field in json.loads(fields) if field.get("key") == "remote_ip")
		# Longest first, so 10.0.0.33 is replaced before 10.0.0.3; placeholders keep a
		# replacement from being matched by a later address.
		addresses = sorted((address for address in seen if self.__is_remote(address)), key=len, reverse=True)
		columns = (("network_flows_1m", "remote_ip"), ("events", "title"), ("events", "summary"), ("events", "fields"))
		for index, address in enumerate(addresses):
			for table, column in columns:
				conn.execute(f"UPDATE {table} SET {column} = replace({column}, ?, ?) WHERE instr({column}, ?) > 0", (address, f"@@{index}@@", address))
		for index, address in enumerate(addresses):
			replacement = f"2001:db8::{index + 1:x}" if ":" in address else f"198.51.100.{index + 1}"
			for table, column in columns:
				conn.execute(f"UPDATE {table} SET {column} = replace({column}, ?, ?)", (f"@@{index}@@", replacement))

	@staticmethod
	def __is_remote(address: str) -> bool:
		try:
			parsed = ipaddress.ip_address(address)
		except ValueError:
			return False
		return not (parsed.is_unspecified or parsed.is_loopback)


# endregion

# region Functions


def main() -> int:
	parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
	parser.add_argument("source", type=Path, help="store.db written by the released agent")
	parser.add_argument("release", help="release tag, for example v0.5.0")
	parser.add_argument("out", type=Path, help="fixture to write")
	args = parser.parse_args()
	ReleasedStoreFixture(args.source, args.release, args.out).build()
	return 0


# endregion

if __name__ == "__main__":
	sys.exit(main())
