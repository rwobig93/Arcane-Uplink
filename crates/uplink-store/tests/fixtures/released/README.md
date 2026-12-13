# Released store fixtures

Audience: developers changing `crates/uplink-store/migrations/` or the store's open path.

Each `store-<tag>.db` is a `store.db` written by the released agent of that tag, so `tests/upgrade_from_released.rs` can prove a real data directory upgrades to the current schema. They are never produced by this tree's migrations.

| File | Release | `user_version` | Notes |
|---|---|---|---|
| `store-v0.1.0.db` | 0.1.0 | 10 | Criticality still on the old 0-2 scale; holds one retired `alert_fired` event that migration 0012 deletes |
| `store-v0.5.0.db` | 0.5.0 | 13 | |

## What the tests check

- Every table keeps its rows through the upgrade, except the `alert_fired` events migration 0012 removes on purpose
- `user_version` ends at the newest migration and a second open changes neither the schema nor any row
- 0.1.0 event criticality is mapped to the four-level scale (1 to 2, 2 to 3)
- A database whose `user_version` is above what this build knows fails with `StoreError::SchemaTooNew` and the file is left byte for byte unchanged

## What is and is not preserved

- Preserved: settings (including the saved alert rules and event settings blobs), alerts, actions log, installs, network flows, metric samples and rollups, probe runs and hops, reachability and reliability events, events with their read marks
- Not preserved: `alert_fired` events from 0.1.0 (the kind no longer exists; the alerts table still holds those alerts)
- Downgrade is not supported: an older agent refuses a newer database, logs why and stops without restarting in a loop (exit status 78, listed in the systemd unit's `RestartPreventExitStatus=`; the Windows service stops with exit code 0 because its recovery actions restart on any other code). Install the newer version again, or move the data folder aside to start empty

## Regenerate a fixture

Only needed for a new release tag; existing fixtures never change.

1. Build the released agent from its tag in a worktree under `temp/`: `git worktree add temp/compat-fixtures/<tag> <tag>` and `cargo build -p uplink-agent --locked` there.
2. Run it once on a scratch data directory and a side endpoint for about three minutes, so it records installs, flows and one-minute rollups, then stop it:

   ```powershell
   uplink-agent.exe console --endpoint \\.\pipe\arcane-uplink-fixture --data-dir <scratch>
   ```

3. Turn the database into the fixture. The script copies it (the scratch database is not modified), seeds the rows a short run cannot produce (alerts, an action, probe runs and hops, a reachability event, read marks, older-criticality events) with that release's own schema, thins bulky rows and replaces LAN addresses:

   ```powershell
   uv run --no-project python -I scripts/fixtures/released_store_fixture.py <scratch>\store.db <tag> crates/uplink-store/tests/fixtures/released/store-<tag>.db
   ```

4. Add the tag to the tests in `tests/upgrade_from_released.rs` with its `user_version`.
