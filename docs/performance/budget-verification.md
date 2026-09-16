# Performance budget verification (item 4-4)

Measured results for Arcane Uplink's stated performance budgets. Audience: agents and
maintainers. Date: 2026-09-16. Harness: `scripts/perf/` (see
[`scripts/perf/README.md`](../../scripts/perf/README.md)).

Every number below was taken on an otherwise idle machine, was repeated at least three
times, and is reported as median with spread. Numbers that could not be taken honestly
are recorded as NOT MEASURED with the reason - none are estimated.

## Reference machine

| Property | Value |
|---|---|
| CPU | AMD Ryzen 9 9950X3D, 16 physical / 32 logical cores |
| RAM | 192 GB |
| Disk | Samsung SSD 9100 PRO (NVMe), repo and temp on NVMe |
| OS | Windows 11 Pro 10.0.26200 |
| GPU / display | NVIDIA RTX 5090, 3440x1440 attached (unlike the 0-2 spike host, which had no monitor) |
| Shell privilege | **Not elevated** |
| Commit | `4368a7a` |

Machine state during each run is recorded in the result JSON (`target/perf/results/`):
CPU model, core count, elevation, machine-wide CPU during the window, and the top CPU
consumers. No other agent was running; no build ran concurrently with any measurement.
Machine-wide CPU was 2.8-3.0% during agent-idle windows and 11.7-12.2% during
agent-load windows (the latter is the harness's own load generator).

## Results

| Metric | Budget | Measured (median) | Spread | Machine state | Pass/fail |
|---|---|---|---|---|---|
| Store writer, 2000 series/s (debug) | <=2% | **8.60%** (4-4, before item 4-7; not re-measured) | 8.18-8.64% | idle, NVMe | **FAIL** (4.3x) |
| Store writer, 2000 series/s (release) | <=2% | **3.03%** after item 4-7 (batched `insert_samples` + `wal_autocheckpoint` 10,000 pages); was **6.77%** at 4-4 | 3.02-3.04% (4-4: 6.71-6.85%) | no cargo/rustc running (checked before, during and after each run), VS Code using ~1.3 cores, machine-wide CPU median ~7%, NVMe; the pre-4-7 build (`0a5168b`) re-run interleaved under the same conditions gave 7.23% (7.19-7.76%) | **FAIL** (1.5x; was 3.4x) - 4-4's per-row diagnosis corrected to WAL checkpoint frequency, see [`temp/finished/4-7-store-writer-batched-samples.md`](../../temp/finished/4-7-store-writer-batched-samples.md) |
| Agent idle CPU | <=1% | **2.395% of one core** (0.075% of 32 cores) | 2.289-2.472% | idle, unelevated | **FAIL** vs one core / pass vs whole machine - see note |
| Agent idle RSS | <=80 MB | **74.5 MB** | 74.3-74.9 MB | idle, unelevated | **PASS** (7% headroom) |
| Agent under local load, CPU | (no budget; 1 Gbps budget is <=3%) | **2.744% of one core** | 2.672-2.916% | 40 churn processes + loopback TCP | not the budget scenario |
| Agent under local load, RSS | - | **75.4 MB** | 75.2-75.9 MB | as above | - |
| Agent under ~1 Gbps attributed traffic | <=3% CPU | NOT MEASURED | - | - | needs elevation + iperf3/second host |
| Database growth at default retention | <=500 MB | **3.48 MB/h** raw growth (median of 3, `samples_raw` only) | 3.29-3.66 MB/h | idle, unelevated, WAL-checkpointed reads, ~77s windows | not a steady-state figure - see corrected finding below |
| UI visible dashboard CPU | <=15% of one core | NOT MEASURED | - | - | needs a GUI session |
| UI visible dashboard RSS | <=400 MB | NOT MEASURED | - | - | needs a GUI session |
| UI hidden / tray CPU | <=1% | NOT MEASURED | - | - | needs a GUI session |
| WebView per effects tier (Full/Reduced/Minimal) | 0-2 thresholds | NOT MEASURED | - | - | needs a GUI session |

### Note on the agent idle CPU budget

The budget "agent idle <=1% CPU" does not state a core basis. Both readings are given
because they land on opposite sides: 2.395% of **one core**, 0.075% of the **whole
32-core machine**. Judged against one core (the stricter reading, and the basis used
for the UI budgets) it fails by 2.4x. This basis needs a decision; on a 4-core
reference machine the same absolute cost would be 0.6% of the machine.

## Store writer: what the 2-8 WAL fix changed

Re-run was required because item 2-8 moved WAL checkpoints out of the shared write
batch. Comparison of every number taken so far:

| Run | Build | Machine state | Result |
|---|---|---|---|
| Item 1-2 baseline | debug | not recorded | ~6-7.5% (230-270s) |
| Item 2-12 | debug | **loaded** (~45% CPU from other builds) | 10.28% (370s) |
| This run | debug | idle | 8.60% median (8.18-8.64%) |
| This run | release | idle | 6.77% median (6.71-6.85%) |

The WAL checkpoint fix produced **no measurable improvement**. The 10.28% reading was
inflated by the concurrent build load (as 2-12 suspected), and on an idle machine the
debug figure settles at 8.60% - still above the 1-2 baseline's claimed ~6-7.5% and
4.3x over budget. The budget is missed regardless of build profile.

### Diagnosis: corrected by item 4-7 - WAL checkpoint frequency dominated, not per-row overhead

**4-4's original claim below - "per-row overhead (boxed closure, oneshot ack, uncached
`execute`), not disk and not codegen" - is superseded.** Targeted timing in item 4-7
(raw rusqlite on the real schema/pragmas, timing `execute` and `commit` separately)
found the per-row machinery cost ~0.15us/row, the uncached statement ~3us/row, and the
SQL itself ~1us/row - all minor. Full harness and numbers in
[`temp/finished/4-7-store-writer-batched-samples.md`](../../temp/finished/4-7-store-writer-batched-samples.md).

- **Commit was dominated by SQLite's default WAL checkpoint, not fsync.** `samples_raw`
  is `WITHOUT ROWID` clustered by `(series_id, ts)`, so a 500-row commit dirties ~500
  leaf pages and appends ~500 WAL frames - enough that the default 1,000-page
  `wal_autocheckpoint` fired almost every other commit, copying and syncing ~1,000
  pages each time. 4-4 was right that the 16.8 ms/transaction figure was too slow for a
  bare NVMe fsync, but wrong about the cause: each transaction was carrying a
  checkpoint's worth of page copies plus two syncs, not per-row Rust overhead.
- **4-4's proposed fix (batching alone, no checkpoint change) measured 4.92% of one
  core** at full scale (7.2M rows, `prepare_cached`, 2000 rows/tx) - a real
  improvement, but 2.4x over the 2% budget, so batching was necessary but not
  sufficient.
- **The shipped fix** - batch per tick with rows counted toward
  `BatchConfig::max_rows`, plus raising `wal_autocheckpoint` to 10,000 pages -
  measured **3.03% median (3.02-3.04%)** against a re-measured 7.23% (7.19-7.76%)
  baseline, a 2.4x reduction. Still **FAILS** the 2% budget (1.5x).
- **Trade-off taken:** under `synchronous = NORMAL`, a power loss or OS crash can lose
  more uncheckpointed commits - the window grew from ~1,000 to ~10,000 pages,
  estimated (not measured) at ~3 minutes of telemetry instead of ~20s at the agent's
  sampling rate. The `-wal` file also grows to ~40 MB before it recycles.
- **Remaining levers, pending a decision** (each spends more of the budget; none of
  these is shipped):
  1. 8 MB writer cache - measured 2.30% (with the 10,000-page checkpoint), adds up to
     ~6 MB of agent RSS.
  2. 20,000-page checkpoint - measured 2.19%, doubles the WAL (~80 MB) and the
     power-loss window.
  3. Both combined - not measured, probably lands just under 2%.
  4. A time-bucketed schema migration clustering `samples_raw` by time instead of
     `(series_id, ts)` - the only lever that removes the one-page-per-row write, but it
     changes `query_series`'s query plan.

## Correction (2026-09-16): "the agent persisted zero rows" was a harness artifact, not a defect

Originally reported here, and kept below for the record since item 4-8 was filed
against it and had already started acting on it before the correction:

> During the DB-growth measurement the store did not grow at all in any 60s window.
> This was verified separately, twice, with the WAL replayed:
>
> - `store.db` stayed 4,096 bytes; `store.db-wal` stayed exactly 168,952 bytes across
>   55s of steady-state running.
> - `samples_raw` and `series_metadata` both returned **0 rows** at t=20s, t=60s, and
>   after a clean stop.
>
> Probable cause, not confirmed: `sample_once` handles a sampler error by calling
> `set_health(CollectorHealth::Degraded { .. })` and returning early
> (`crates/uplink-collectors/src/resources/service.rs:120`), logging nothing.
>
> Consequences: the database-growth budget cannot be measured until this is resolved,
> and the agent CPU figures above are for an agent doing no store writes - the true
> idle cost is likely **higher**, not lower.

**This was wrong.** Item 4-8
([`temp/finished/4-8-agent-sampler-health-visibility.md`](../../temp/finished/4-8-agent-sampler-health-visibility.md))
reproduced the agent persisting correctly - 636 samples in 25s, 1,238 in 53s, 2,288 in
95s - and traced "zero rows" to three faults in *this item's own harness*, not the
product:

1. Row counts were read from `store.db` without its `-wal` sidecar. All committed data
   lives in the WAL until checkpointed; copying `store.db` alone and querying it
   returned 38 of 1,238 real rows, and against a fresh 4,096-byte main file (migrations
   applied, nothing checkpointed yet) the same WAL-blind read returns exactly 0 - the
   number originally reported here.
2. `AgentHarness.DbSizeBytes()` measured raw file-size delta. WAL mode preallocates and
   recycles the `-wal` file, so `store.db` + `store.db-wal` can be byte-identical at two
   points in time while thousands of rows land in between.
3. `AgentHarness.Stop()` deleted the whole data directory before any after-the-fact
   check could run against it.

Separately (not this doc's bug, but worth recording since the symptom is identical):
two of 4-8's own early "zero rows" reproduction attempts were Git Bash mangling
`\\.\pipe\` into `\.\pipe\`, so the agent correctly failed its IPC bind and exited 1 -
invisible because that fatal error only went to `eprintln!` (now also written into the
run's log directory, see `crates/uplink-agent/src/main.rs`).

### What survived the correction and what didn't

- **CPU and RSS numbers above are unaffected and stand as originally measured.** The
  agent was writing to the store the entire time those figures were taken; only the
  after-the-fact row/size check was broken. The "true idle cost is likely higher"
  remark above did not hold and is retracted.
- **"the agent persisted zero rows" did not hold** and is retracted; the store persists
  as designed (see 4-8's per-pillar table: resources, installs and network all persist
  at runtime; reachability persists nothing only because no targets are configured by
  default).
- **The database-growth budget row above is now a real measurement**, not a gap - see
  next section for method and numbers.

### Database growth, measured (this item, fixed harness)

`scripts/perf/Measure-AgentPerf.ps1` was fixed per 4-8's follow-up: `AgentHarness` now
calls `cargo xtask checkpoint-db`, which runs `PRAGMA wal_checkpoint(TRUNCATE)` (the
same technique `uplink-store`'s own retention job already uses to make its on-disk size
checks meaningful) before reading `store.db`'s size and row counts, and no longer
deletes the data directory until after both the "before" and "after" reads are taken.

Idle scenario, unelevated, temp data dir (never the per-user store), 3 runs, ~77s
measurement window each (20s warmup, 60s sample window, then agent stop before the
"after" read):

| Run | DB growth | `samples_raw` rows | Rate |
|---|---|---|---|
| 1 | 81,920 bytes (80 KB) | 1,950 | 3.66 MB/h |
| 2 | 77,824 bytes (76 KB) | 1,948 | 3.48 MB/h |
| 3 | 73,728 bytes (72 KB) | 1,750 | 3.29 MB/h |
| **Median** | **76 KB** | **1,948** | **3.48 MB/h** |

1,948 rows over a ~76.8s window is ~25.3 samples/s aggregate - consistent with 4-8's
independently-measured ~23-30 samples/s across 50 series.

This is real, measured growth, but it is **not** a steady-state figure against the
<=500MB budget: it is raw `samples_raw` growth over a 77s window with no rollup or
retention pruning exercised (`crates/uplink-store/src/retention.rs`'s size-cap/age-cap
job is specifically designed to bound steady-state size and did not get a chance to run
here). Extrapolating this rate linearly (3.48 MB/h x 24 x 30 ~= 2.5 GB/month) would
overstate real long-run size for that reason - it is not reported as a pass/fail. A
valid steady-state number needs a run long enough for retention to engage, which
remains **NOT MEASURED**.

## Caveats on the agent numbers

- **Unelevated.** The Windows ETW network collector needs Administrator or Performance
  Log Users (`crates/uplink-collectors/src/network/windows/etw.rs:322`). It does not
  disappear: `start()` catches the denial and falls back to `SourceKind::ConnectionTable`
  with `degraded_reason = "connections only: ETW session ... unavailable"`
  (`network/windows/select.rs:53`). So the network collector was running in
  connection-table mode without byte counts. An elevated run will measure more work.
- **PawnIO absent**, so CPU-temperature sampling was inactive (logged at startup).
- **The load scenario is not the 1 Gbps budget.** It generates 40 long-lived processes
  plus a loopback TCP transfer. It does not sustain or measure 1 Gbps of attributed
  traffic.

## Needs a GUI session (cannot be done headlessly)

None of these can be produced without a human on the desktop; no figures are estimated
for them. `scripts/perf/Measure-UiPerf.ps1` samples CPU/RSS once the app is running and
the tier is pinned - see `scripts/perf/README.md` for the procedure.

1. **UI visible dashboard** - <=15% of one core, <=400MB RSS, on the resources route.
2. **UI hidden / tray** - <=1% CPU, confirming charts and the effects layer actually pause.
3. **WebView per effects tier** - Full, Reduced and Minimal separately. Spike 0-2
   measured ~66% of a core and ~586MB with no tiers and **no attached monitor** (so it
   was not vsync-limited). This machine now has a real 3440x1440 display, so a re-run is
   worth doing on its own.
4. **8 charts at 1h/1s** under 15% of a core (item 3-1).
5. **500-connection live table** (item 3-3).
6. **5,000-package inventory scroll** (item 3-2).
7. **Heatmap legibility at high core counts** (item 3-1) - this box has 32 logical cores.
8. **FPS / dropped frames** for any of the above: the app samples FPS internally
   (`ui/src/design/effects/tier/FpsSampler.ts`) but does not expose it to a native
   caller, so it must be read from WebView devtools.

Note for whoever runs these: no UI binary is currently built (`cargo xtask build` or
`cargo xtask dev` first), and the effects tier must be pinned in
**Settings -> Theme -> effects tier** because the harness cannot set it.

## Follow-ups proposed

| Item | File | Approach |
|---|---|---|
| Store writer throughput | `temp/finished/4-7-store-writer-batched-samples.md` | **Partially done** - batched `insert_samples` (row-weighted `max_rows`) plus `wal_autocheckpoint` 10,000 pages shipped, 3.03% median, down from 7.23%; still fails the 2% budget (1.5x). Pending decision on the remaining levers: 8 MB writer cache (2.30%), 20,000-page checkpoint (2.19%), both combined (not measured), or a time-bucketed schema migration |
| ~~Agent persists no samples~~ | `temp/finished/4-8-agent-sampler-health-visibility.md` | **Done** - was a harness measurement artifact, not a product defect; see the correction above. 4-8 also fixed a real (different) silent-degraded-health bug it found along the way |
| Agent idle CPU budget basis | (decision, no file) | Define whether "<=1% CPU" means one core or the whole machine, then re-judge the 2.395% reading |
| Database growth steady-state | (this doc, no file yet) | Raw growth rate is now measured (3.48 MB/h median, see above); a valid <=500MB verdict still needs a run long enough for `uplink-store`'s retention/size-cap job to engage |

## Reproducing

```powershell
cargo build -p uplink-agent
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1
cargo test --release -p uplink-store --test bench_writer -- --ignored --nocapture
```

`Measure-AgentPerf.ps1` builds `cargo xtask` itself if it isn't already built (needed
for the WAL-aware `checkpoint-db` DB-growth reading above).

Linux equivalents (`scripts/perf/measure-agent.sh`, `measure-ui.sh`) are written but
**have not been run** - no Linux desktop or VM was available here. The Ubuntu 24.04
GNOME Wayland reference machine in the item brief remains entirely unmeasured.
