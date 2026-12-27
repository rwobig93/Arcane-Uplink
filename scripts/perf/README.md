# Performance budget harness

Audience: maintainers measuring Arcane Uplink against its stated performance
budgets. Results and analysis live in
[`docs/performance/budget-verification.md`](../../docs/performance/budget-verification.md).

Budgets under test:

| Scenario | Budget |
|---|---|
| Agent idle | <=2% CPU, <=80MB RSS |
| Agent under ~1 Gbps attributed traffic | <=3% CPU |
| Store writer, 2000 series/s | <=2% CPU |
| Database growth at default retention | <=500MB |
| Widget, per open widget | <=80MB private bytes delta, <=1% of one core at a 1s update |
| UI visible dashboard | <=15% of one core, <=400MB RSS |
| UI hidden to the tray | <=1% of one core |

## Scripts

| Script | Measures | Needs a human? |
|---|---|---|
| `Measure-AgentPerf.ps1` / `measure-agent.sh` | Agent CPU, RSS and store growth, idle and under generated load; `-AttachPid` (PowerShell) samples an already running agent, such as a privileged one, without starting or stopping it | No |
| `Measure-AgentThreadCpu.ps1` | Idle agent CPU decomposed by OS thread - no elevation needed, unlike ETW/WPR CPU sampling; `-AttachPid` samples an already running agent | No |
| `Measure-WidgetPerf.ps1` | Per-widget CPU and memory cost of the `uplink-ui` process, by difference, per kind, mode and feed (agent or fallback), at N=0/1/2/4 widgets | No - it seeds the widget config and relaunches the UI itself |
| `Measure-FramePacing.ps1` | Main window redraw pacing (p50/p95/p99/max, missed frames) on an effects theme, without and with an agent | No - it launches the UI itself |
| `Measure-InputLatency.ps1` | Sidebar click to page-visible latency (p50/p95/max), optionally across a first-run warm-up window | No - it launches the UI itself |
| `Measure-UiPerf.ps1` | UI process CPU and working set, main window visible and hidden to the tray | No - it launches the UI itself |
| `Measure-DiskScan.ps1` / `measure-disk-scan.sh` | Disk scanner throughput, retained and peak memory, cancel latency; `-Source Mft` also MFT read time, reader memory and parity with the walker | `-Source Mft` needs an elevated console |
| `Measure-StoreWriterBisect.ps1` | Store writer benchmark (`bench_writer`) at several git refs on one machine (default `main` vs `17472ce^`): wall-clock proxy and process CPU percent, bytes written, machine load before and during | Yes - run on a quiet machine, ideally the physical one |
| `../bench-resources.ps1` / `.sh` | Resources sampler CPU only | No |

## Development builds only

The UI and agent scripts drive development builds only, so an installed Arcane Uplink and its service may stay running. A development build has its own settings (`%APPDATA%\dev.arcaneuplink.app-dev`), logs (`%LOCALAPPDATA%\ArcaneUplink-Dev\logs`) and agent endpoint (`\\.\pipe\arcane-uplink-dev`). Debug builds are development builds. For release numbers, build into a separate target folder, never `target/release`, which packaging reads:

```powershell
cargo build --release -p uplink-app -p uplink-agent --features uplink-app/dev-identity,uplink-agent/dev-identity --target-dir target/dev-identity
```

The scripts refuse a binary without the development names, and an `ARCANE_UPLINK_ENDPOINT` that names the installed service's pipe. Only other development processes count as already running; the shared values and checks live in `lib/DevIdentity.psm1`. `-AttachPid` samples whatever process you name.

`PerfCommon.psm1` holds `Logger`/`ScriptControl`/`MachineState`/`UiProcessSampler` and the UI run helpers (`UiRunConfig`, `UiLauncher`, `UiWindows`, `UiBudget`, `FramePacingSummary`),
used by the `Measure-*.ps1` UI scripts via `using module` (not dot-sourcing - see that file's own
doc comment for why PowerShell classes need it). It is not a script to run on its own.

`tests/` holds the Pester specs for the pure classes in these scripts
(`tests/Run-PesterTests.ps1` runs them all; `cargo xtask test` calls it).
The store budgets are Rust integration tests, not scripts here:

```powershell
cargo test --release -p uplink-store --test bench_writer -- --ignored --nocapture
cargo test --release -p uplink-store --test bench_maintenance -- --ignored --nocapture
```

- `bench_writer` drives 2000 series for a simulated hour and prints wall time, process user + kernel CPU and bytes written to storage. The wall-clock figure counts I/O wait, so read the CPU line
- `bench_maintenance` seeds a store and times the rollup, retention and size-cap jobs through the real writer with a concurrent ingest probe (max wait per job), live vs file size and `EXPLAIN QUERY PLAN` for each maintenance statement. The default seed runs in minutes; `STORE_BENCH_SERIES`, `STORE_BENCH_RAW_HOURS`, `STORE_BENCH_1M_DAYS` and `STORE_BENCH_1H_DAYS` scale it (500 / 26 / 31 / 366 is the 2.7 GB store)

Run them in `--release` - debug differs by roughly 6x, and
debug numbers are not a product measurement. See the results doc.

## Measure the agent

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1
```

Starts `uplink-agent console` against a scratch data dir, warms up, samples
for 60s, repeats 3 times per scenario, and writes JSON to
`target/perf/results/`. Build the agent first (`cargo build -p uplink-agent`), or
pass the release development build with `-AgentExe`.

One thing changes what this measures, and it is recorded in the JSON:

- **Elevation does not add the privileged collector here.** This script always
  starts the agent as plain `console` (`PrivilegeMode::Degraded`,
  `crates/uplink-agent/src/run.rs`), which never attempts the ETW network
  collector - `SourceSelector::initial` maps `Degraded` straight to the
  connection-table source. Running the script from an elevated shell changes
  nothing; the collector's cost is absent from every number this script has
  ever produced. **Any number gathered under the old assumption that
  elevation was enough excluded the privileged collector entirely - do not
  trust it as a full-collector measurement.** Getting a real number needs a
  privileged agent (`uplink-agent console --privileged` from a genuinely
  elevated shell, or the installed service) sampled separately; this script
  does not do that yet.
- **Machine state.** Every run records CPU model, core count, machine-wide CPU
  during the window and the top CPU consumers. A number taken while `cargo` is
  building is not a valid number - discard it rather than reporting it.

The `load` scenario generates process churn plus loopback TCP traffic and
reports the transfer rate it actually achieved. It is **not** the 1 Gbps
network-attribution test, which needs `iperf3` against a second host (or a
link that can sustain it) plus a privileged agent.

## Measure widgets

The iced app (`uplink-ui`, built from `crates/uplink-app`) hosts the main
window and every widget window in one process, so a widget's cost cannot be
read off a process of its own. `Measure-WidgetPerf.ps1` measures by difference
instead, and the input is a config file, not clicking through the app:

```powershell
# build the development binaries first, see "Development builds only"
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3
```

For each widget count N it:

1. backs up the development `<app config dir>/widgets.json` and `tray.json`
   (`%APPDATA%\dev.arcaneuplink.app-dev`), writes N widgets of `-Kind`/`-Mode` and
   `closeToTrayEnabled`, and launches `uplink-ui`;
2. hides the main window through the app's own close-to-tray path (WM_CLOSE to
   the window titled exactly `Arcane Uplink`; widget windows are titled
   `Arcane Uplink widget`), and requires it to stay hidden after a settle
   delay - failing loudly if the app quits instead, which means no tray icon
   exists on the machine (`-AllowVisibleMainWindow` measures with the main
   window visible on purpose);
3. samples the process's CPU, private bytes and working set for
   `-WindowSeconds`, `-Repeats` times, then stops the process it started.

The per-widget cost is `(total(N) - total(0)) / N`, checked against the budget
for every measured N. **Private bytes** is the memory pass/fail metric;
working-set RSS is printed alongside as information only. The first widget
also carries one-time costs (the shared data feed, the first window's GPU
surface), so the per-widget figure falls as N rises; the marginal cost
between consecutive counts is printed as well. The main window's own cost is
common to every N and cancels out. The final line is one verdict: `PASS`,
`FAIL`, `UNKNOWN` (a figure was missing - never a pass) or `NOT MEASURED`.

Behaviours worth knowing:

- **Close your development `uplink-ui` first.** The script refuses to start while
  one is running (the installed app does not count): the app is single-instance, so a second launch would hand off to
  the running one and measure nothing. It only ever stops the process it
  launched.
- **Config files are restored.** `widgets.json` and `tray.json` are restored
  byte-identically on success and failure (or removed again if they did not
  exist), so a run never changes the operator's layout or close-to-tray
  preference. The SHA-256 before and after is printed (`ConfigFileGuard`).
- **Builds.** `target/dev-identity/release/uplink-ui.exe` is preferred, falling
  back to `target/debug` with a warning (debug CPU is not a product number).
  `-UiExe` and `-AgentExe` override.
- **Agent.** Unless `-SkipAgent`, a scratch `uplink-agent console` is started
  on its own endpoint against a freshly stamped data directory under
  `target/perf/` and removed afterwards (an agent already serving the
  development endpoint is used and left alone). The route is recorded
  as `machine.feedRoute` (`console-agent` or `fallback`); a
  scratch agent that does not stay up is reported loudly as
  `agentStartFailed`/`agentStartFailureReason`, never silently treated as no
  agent.
- **Kinds and modes.** `-Kind` is `full`, `compact-horizontal`,
  `compact-vertical`, `gauges` or `per-core`; `-Mode` is `window`,
  `always-on-top` or `on-desktop` (`AlwaysOnTop` and `OnDesktop` spellings are
  accepted too; `on-desktop` is Windows only). Repeat per combination of
  interest.
- **Feed.** `-Feed Agent` (default) measures widgets fed by the agent through
  the host router: an agent already serving the development endpoint is used as
  is, otherwise a scratch console agent is started. `-Feed Fallback` measures the
  in-process collectors: the UI is pointed at an unreachable
  `ARCANE_UPLINK_ENDPOINT`. A combination the machine cannot produce
  is refused with the reason (`[WidgetFeedPlan]`), never recorded under the wrong
  route; the feed is in the result JSON (`machine.feed`) and its file name.
  Matrix example: `foreach ($m in "window","always-on-top","on-desktop") { Measure-WidgetPerf.ps1 -Feed Agent -Mode $m -Counts 0,1,3 -WindowSeconds 60 }`.
- **Smooth animations.** `-NoSmoothAnimations` seeds `smoothAnimations: false` in every widget (default on); the result JSON records `machine.smoothAnimations` and `machine.icedBackend`. Set `ICED_BACKEND=tiny-skia|wgpu` in the shell to pick the renderer.
- **`-Counts`** takes `0,1,2,4` from either `-File` or `-Command` (parsed by
  `[WidgetCountsParser]::Parse`), must include the `0` baseline, and every
  value must be 0-16 - this is a budget harness, not a stress test.

### Contaminated windows

A sampling window can be contaminated by unrelated system load.
`[ExternalLoadAnalyzer]` diffs a start/end snapshot of every other process
around each window (excluding the app and the script's own PowerShell) and
judges it against **this run's own baseline**, because steady background load
(a chat client, an editor, a game launcher idling at a combined 15-16% of one
core) never corrupts a measurement - a *change in conditions between windows*
does:

- **`-ExternalLoadDeviationThresholdPercent`** (default **10.0** points of one
  logical core): a window is excluded when its external load departs from the
  median across the run by more than this. Honest limitation: a run that is
  uniformly busy end to end shows no outlier.
- **`-ExternalLoadAbsoluteCeilingPercent`** (default **50.0**% of one core): an
  absolute safety net for a machine pinned throughout (e.g. by a build).

Because a relative rule needs every window before it can judge any one of
them, the decision is made once, at the end of the run
(`[WidgetBudgetReport]::FinalizeExternalLoadExclusions`). Each window carries
`provisionalIsContaminated` (the in-run, ceiling-only judgment),
`isContaminated` (final), `baselineExternalCpuPercentOfOneCore` and
`deviationFromBaselinePercent`, and the JSON's `externalLoadFinalized` says
whether the final decision has run. A flagged window is excluded from every
median and logged by name with the offending processes. An N with fewer than 2
clean windows is **NOT MEASURED** - never 0, never a pass; re-run it with less
background load. A short probe at the start warns only when something already
exceeds the ceiling.

### Partial results

Each N's results are flushed to the output JSON as soon as that N finishes
(`partial: true` until the whole run completes), so a later failure keeps
every N measured so far. If a window fails, the error says whether
`uplink-ui` exited (with its exit code, or "unknown" if unreadable - never a
guessed number) or something else threw while sampling.

## Measure UI frame pacing and UI CPU and memory

Both scripts drive the release development UI (see "Development builds only"),
refuse to start while another development `uplink-ui` runs, and back up `ui.json`,
`tray.json` and `widgets.json`, restore them byte-identically even on failure and
print their SHA-256 before and after. Record the renderer with every number: the
result JSON carries the `renderer:` line of `uplink-ui.log`, and a
`backend=tiny-skia` line means software rendering.

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-FramePacing.ps1
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Repeats 3
```

`Measure-FramePacing.ps1` launches the UI on the Overview route with an effects
theme (`-Theme`, default `tron`) and `UPLINK_FRAME_PROBE=<path>`. The in-app
probe (`crates/uplink-app/src/platform/frame_probe.rs`) records the interval
between redraws of the main window after a 10 s warmup and writes p50, p95, p99,
max and missed frames (interval over 1.5x the median) as JSON every 10 s and on
exit. It has a `detached` pass (no agent) and an `attached` pass (an agent serving
the development endpoint feeding pillar data; run it with `--privileged` for the
privileged collectors). Which pass is possible depends on the agent already
running: the other pass is reported as skipped with
the reason, and the delta is printed only when both ran.

With `-HoverSidebar` it seeds `sidebar_collapsed` in `ui.json` and runs the reachable agent state twice: cursor parked outside the window, then the cursor sweeping down the ten collapsed nav icons (`-DwellMs`, default 600 ms per icon), and prints the sweep minus outside delta. `-Page` picks the route (default `overview`); `-TitleBarHeight` and `-ToggleRowHeight` position the icons. The Win32 input helpers and sweep geometry live in `lib/UiInput.psm1`, shared with `Measure-InputLatency.ps1`. `-ExpandedSidebar` keeps the sidebar expanded and sweeps Reachability (the one entry with a tooltip) and the entry below it, to measure tooltip wakes.

`Measure-UiPerf.ps1` samples CPU (percent of one core) and working set for the
main window visible on the chosen route and hidden to the tray (the real
close-to-tray path), `-Seconds` (default 60) each, and compares them with the
budget rows: visible <=15% and <=400MB, hidden <=1%. `-Route` (default `resources`, keeping older rows comparable; `overview` is the app default) picks the page the app launches on and is recorded as `route` in the JSON. `widgets.json` is emptied
for the run, so the hidden figure is the N=0 baseline of
`Measure-WidgetPerf.ps1`.

## Measure the disk scanner

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-DiskScan.ps1
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-DiskScan.ps1 -Source Mft -Volume C
```

```bash
scripts/perf/measure-disk-scan.sh            # warm
sudo scripts/perf/measure-disk-scan.sh --cold
```

Both build `crates/uplink-osops/examples/diskscan_bench.rs` in release, generate
a synthetic tree (`--entries`, default 1,000,000) under
`target/perf/diskscan-tree/` once and reuse it, run three warm scans plus a cancel
run, and fail naming each metric that misses its budget: at least 100,000
entries/s, at most 80 MB retained and 150 MB peak per million entries, cancel
within 250 ms. They refuse to run while `cargo` or `rustc` is running. Windows
walker runs are warm only (a cold cache needs a reboot); the Linux script drops
the page cache before each run when run as root with `--cold`.

`-Source Mft` refuses to start unless the console is elevated, runs the MFT source
three times on the volume (at most 3 s per million entries warm, reader peak at
most 64 MB) and walks the same volume once for the parity count (expected 0
unexplained folder differences). The example can also be run directly:
`diskscan_bench --root <path> [--threads N] [--cancel-after-ms N] [--json <out>]`.

Frame pacing during a scan uses the existing tool: start
`Measure-FramePacing.ps1 -Page storage`, then start a scan from the Storage tab
by hand within the warmup window, and compare with a run without a scan.

## Compare the store writer across refs

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-StoreWriterBisect.ps1 -Refs main,17472ce^ -Repeats 3
```

For each ref it creates a detached worktree `temp/perf/bisect-<ref>`, builds
`crates/uplink-store/tests/bench_writer.rs` in release into a shared
`temp/perf/bisect-target`, then runs `--ignored --nocapture --test-threads=1`
`-Repeats` times, each under `-TimeoutMinutes` (default 45). Machine-wide CPU is
sampled for 5 s before each run and every 2 s during it. It parses the bench's
wall-clock proxy, process user and kernel CPU and bytes-written lines for both
cadences (per tick and 5 s window), and writes
`temp/perf/store-writer-bisect-<timestamp>.json` plus a `.md` table of medians.
Worktrees are removed when it finishes or fails; the shared build directory is
removed too unless `-KeepTarget` is given. It refuses to start while `cargo` or
`rustc` is running.

Run it on a quiet machine, ideally the physical machine the 2% budget was
recorded on; a loaded VM inflates the kernel time and the bytes written for
both refs. If `main` is clearly worse than `17472ce^` on the same machine, the
savepoint or writer-thread change is the suspect; otherwise re-baseline the
store writer row in the results doc with the machine noted.

## Output

All results land in `target/perf/results/` (already gitignored via `/target/`)
as one JSON per invocation, containing machine state, per-window samples, and
the median/spread printed at the end. Copy the numbers you intend to keep into
the results doc - `target/` is disposable.
