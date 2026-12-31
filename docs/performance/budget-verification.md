# Performance budgets

Audience: maintainers who check Arcane Uplink against its performance budgets or change code that is on a hot path (the store writer, collectors, the app's redraw and widget feed).

The measured results below are historical. They were taken during development before 1.0 and were not re-measured for 1.0, so quote them as a record of what was true then, not as a statement about the shipped build.

## Budgets

| Scenario | Budget |
|---|---|
| Agent idle | <=2% of one core, <=80 MB RSS |
| Agent under about 1 Gbps attributed traffic | <=3% CPU |
| Store writer, 2000 series/s | <=2% CPU |
| Database growth at default retention | <=5.5 MB per series; total database <= series count x 5.5 MB plus process, flow, probe and event data |
| Widget, per open widget | <=80 MB private bytes, <=1% of one core at a 1 s update |
| UI, main window visible | <=15% of one core, <=400 MB RSS |
| UI hidden to the tray | <=1% of one core |
| Disk scan (walker, warm) | >=100,000 entries/s, <=80 MB retained and <=150 MB peak per 1M entries |

## Run the harness

Every script, its flags and how it measures is in [`scripts/perf/README.md`](../../scripts/perf/README.md). The common ones:

```powershell
cargo build -p uplink-agent
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1
cargo test --release -p uplink-store --test bench_writer -- --ignored --nocapture
cargo test --release -p uplink-store --test bench_maintenance -- --ignored --nocapture
```

Rules that keep a number valid:

- Measure on an otherwise idle machine and discard a run that overlapped a build. Each result JSON in `target/perf/results/` records the machine state (CPU model, elevation, machine-wide CPU, top consumers)
- Use release builds for the store benches (`bench_writer`, `bench_maintenance`); debug differs by roughly 6x. `bench_writer` reports process CPU and bytes written beside wall time - the wall figure counts I/O wait
- Plain `console` mode never starts the privileged collectors, elevated shell or not (`PrivilegeMode::Degraded`). A full-collector number needs `console --privileged` from an elevated shell or the installed service
- The `load` scenario is process churn plus loopback TCP. It is not the 1 Gbps attribution test, which needs `iperf3` against a second host and a privileged agent
- Virtual machines distort clock reads and scheduling. Record whether a number came from a VM or physical hardware, and do not compare across the two

## Historical results

Measured 2026-09 to 2026-12 on a Windows 11 development machine (Ryzen 9 9950X3D for the agent rows, a Xeon Platinum 8168 virtual machine with the tiny-skia software renderer for the iced UI and widget rows). Not re-measured for 1.0.

| Metric | Budget | Result then | Verdict then |
|---|---|---|---|
| Store writer, 2000 series/s (release) | <=2% | 5.43% with the default 1,000-page `wal_autocheckpoint` (3.03% with a 10,000-page checkpoint, rejected for the longer power-loss window) | Fail, accepted durability trade-off |
| Agent idle CPU | <=2% | 1.87% of one core | Pass |
| Agent idle RSS | <=80 MB | 74.5 MB | Pass |
| Agent under local load, CPU | no budget | 2.74% | Not the budget scenario |
| Agent under 1 Gbps attributed traffic | <=3% | Not measured | Needs elevation and a second host |
| Database growth | <=5.5 MB per series (was <=500 MB total) | 3.48 MB/h raw growth | No steady-state verdict; needs a run long enough for retention to engage |
| UI visible, Resources route | <=15% CPU, <=400 MB | 3.99% CPU, 44.3 MB peak working set | Pass |
| UI hidden to the tray | <=1% | 0.64% (one launch read 2.11%) | Pass |
| Widget CPU per widget, agent feed, `full` kind | <=1% | 0.47-0.94% in every window mode (N = 1 and 3), after fixing per-point clock reads in the feed update | Pass |
| Widget private bytes per widget | <=80 MB | about 1-2 MB | Pass |
| Disk scan throughput and memory | see budgets | Not measured | Harness added later: `Measure-DiskScan.ps1` |
| Widget CPU and private bytes per widget, `memory-grid` kind | <=1% / <=80 MB | 0.57% (N=1) to 0.22% (N=4), with animations 0.72% to 0.30% / 2.7-4.6 MB, 2026-12-31, experiment build, software rendering | Pass with one known exception, hardware rendering not measured; see [Memory grid widget](#memory-grid-widget-2026-12-31) |

Frame pacing on the `tron` theme with effects tier `high` (Overview route, agent attached): p50 15.0 ms, p95 33.6 ms, p99 34.1 ms, max 45.6 ms over 3304 frames. A detached baseline was not taken. Compare p95, p99 and max across runs, not the missed-frame share, which the 1.5x-median rule inflates.

## Widget smooth animations (2026-12-15)

Release build, `Measure-WidgetPerf.ps1 -Feed Agent -Counts 0,1,4 -Repeats 3 -WindowSeconds 20 -Mode window`, installed service agent as feed (`service-agent`), main window hidden to the tray, widgets.json seeded with `smoothAnimations` on (default) or off (`-NoSmoothAnimations`). Machine: Xeon Platinum 8168 virtual machine, 8-16% of one core of unrelated load (editor, assistant, Docker) throughout; contaminated windows were excluded by the harness. The wgpu rows ran on the `Microsoft Basic Render Driver` (WARP, software), so they are not a hardware GPU number.

| Renderer | Kind | Smooth | N=1 CPU / private per widget | N=4 CPU / private per widget | Verdict |
|---|---|---|---|---|---|
| tiny-skia | full | on | 2.16% / 6.7 MB | 0.66% / 2.1 MB | N=1 over budget, N=4 pass |
| tiny-skia | full | off | 1.74% / 7.0 MB | 0.65% / 2.2 MB | N=1 over budget, N=4 pass |
| tiny-skia | gauges | on | 1.32% / 6.3 MB | 0.50% / 1.8 MB | N=1 over budget, N=4 pass |
| tiny-skia | gauges | off | 1.54% / 6.6 MB | 0.60% / 1.7 MB | N=1 over budget, N=4 pass |
| wgpu (WARP) | full | on | 3.24% / 28.4 MB | 2.19% / 22.2 MB | Fail on CPU |
| wgpu (WARP) | full | off | 3.09% / 31.0 MB | 2.05% / 22.6 MB | Fail on CPU |
| wgpu (WARP) | gauges | on | 3.32% / 30.4 MB | 1.49% / 22.4 MB | Fail on CPU |
| wgpu (WARP) | gauges | off | 3.17% / 30.7 MB | 1.49% / 22.5 MB | Fail on CPU |

- Smooth on versus off differs by less than the run-to-run noise on both renderers (largest gap 0.4 points at N=1, none at N=4), so smooth scrolling on tiny-skia (`TINY_SKIA_SCROLLS`) stays enabled
- The N=1 figure includes the first widget's one-time costs (shared feed, first window surface) and shrinks as N rises; it is over the 1% budget with smooth off as well, so it is not caused by smooth animations
- Private bytes stay far under 80 MB per widget in every row
- The earlier 0.47-0.94% rows in the table above were taken before this branch and with a different load profile; do not compare them directly

## Phase 23 and 24 verification (2026-12-15)

Release build of the branch `feat/pressure-events-widget-motion`, rebuilt immediately before. Machine: Xeon Platinum 8168 virtual machine (8 logical cores, RDP session), software rendering only (`Microsoft Basic Render Driver`, tiny-skia where the setting is Auto), installed privileged service agent as the feed. The machine was not idle: other sessions ran cargo and rustc builds during much of the run (machine-wide CPU 43-61% during the store benches, 9-16% external during the tiny-skia UI harnesses). The harnesses exclude contaminated windows and say so; a run that lost every window is marked not measured. "Old" is the 22-1 baseline taken earlier the same day on the same machine, not the historical rows above.

| Metric | Budget | Old (22-1) | New | Verdict |
|---|---|---|---|---|
| UI visible, Resources route, CPU / peak working set | <=15% / <=400 MB | 0.28% / 41.5 MB | 0.23% / 42 MB | Pass |
| UI visible, Overview route, CPU / peak working set | <=15% / <=400 MB | not measured | 0.05% / 42.4 MB | Pass |
| UI hidden to the tray, Resources / Overview start | <=1% | 0.08% / not measured | 0% / 0% | Pass |
| Frame pacing, Overview, `tron`, agent attached (p50 / p95 / p99 / max) | no budget | 33.3 / 33.9 / 34.4 / 39.4 ms | 33.3 / 33.9 / 34.5 / 35.7 ms (1812 frames, 0 missed) | Unchanged |
| Input latency, default renderer (wgpu on WARP), p50 / p95 / max | no budget | 177 / 272 / 273 ms | 181 / 252 / 263 ms (UI CPU 290%) | Unchanged, WARP-bound |
| Input latency, tiny-skia, p50 / p95 / max | no budget | not measured | 87 / 118 / 163 ms (UI CPU 30.9%) | Informational |
| Widget `full`, tiny-skia, N=1 CPU / private per widget | <=1% / <=80 MB | 2.16% / 6.7 MB | 1.23% / 6.7 MB | CPU fail, memory pass |
| Widget `full`, tiny-skia, N=4 | <=1% / <=80 MB | 0.66% / 2.1 MB | 0.50% / 2.0 MB | Pass |
| Widget `gauges`, tiny-skia, N=1 | <=1% / <=80 MB | 1.32% / 6.3 MB | 0.77% / 6.4 MB | Pass |
| Widget `gauges`, tiny-skia, N=4 | <=1% / <=80 MB | 0.50% / 1.8 MB | 0.44% / 1.6 MB | Pass |
| Widget `full`, wgpu (WARP), N=1 | <=1% / <=80 MB | 3.24% / 28.4 MB | 2.38% / 29.9 MB | CPU fail, memory pass |
| Widget `full`, wgpu (WARP), N=4 | <=1% / <=80 MB | 2.19% / 22.2 MB | not measured | Every window contaminated by external builds |
| Widget `gauges`, wgpu (WARP), N=0/1/4 | <=1% / <=80 MB | 3.32% / 30.4 MB at N=1 | not measured | Every window contaminated by external builds, on both attempts |
| Widget `network-map`, tiny-skia, smooth on, N=1 / N=4 | <=1% / <=80 MB | new kind | 1.23% / 9.3 MB, 0.33% / 2.9 MB | N=1 CPU fail, N=4 pass |
| Widget `network-map`, tiny-skia, smooth off, N=1 / N=4 | <=1% / <=80 MB | new kind | 1.77% / 10.3 MB, 0.64% / 3.0 MB | N=1 CPU fail, N=4 pass |
| Store writer, 2000 series/s, per tick | <=2% | 5.43% (22-1 wall proxy: 55.6% of a simulated hour) | 29.0% process CPU (953 s kernel, 92 s user), 68.4% wall proxy, 101 GB written | Fail |
| Store writer, 2000 series/s, 5 s window plus passive checkpoint | <=2% | no prior number | 14.2% process CPU (450 s kernel, 63 s user), 48.9% wall proxy, 52.9 GB written | Fail |
| Store maintenance (`bench_maintenance`, default seed: 100 series, 2 h raw, 2 d 1m, 30 d 1h) | no budget | no prior number | minute rollup x120 1.9 s, hour rollup x48 0.74 s, retention 2.6 s (max probe wait 1.17 s), size cap 1.5 s (max probe wait 1.12 s), 195 MiB written | Informational |

Findings:

- Widget N=1 is not within 1% on the `full` kind (1.23% on tiny-skia, 2.38% on wgpu/WARP). It is within 1% on `gauges` on tiny-skia (0.77%). The N=1 figure still carries the first widget's one-time feed and surface cost; N=4 passes on tiny-skia for every kind measured. After 23-29, `full` N=1 fell from 2.16% to 1.23% and `gauges` N=1 from 1.32% to 0.77% on tiny-skia, but `full` is still over budget
- Map widget, smooth on versus off: on is not more expensive than off (N=1 1.23% vs 1.77%, N=4 0.33% vs 0.64%). Run-to-run noise at N=1 on this machine is about 0.4 points, so read it as no measurable cost for smooth, not as smooth being faster
- Network > Map route frame pacing (`-Page network/map`, `glass`, tiny-skia, agent attached, 60 s): 735 frames, p50 99.7 ms, p95 100.5 ms, p99 100.8 ms, max 101.9 ms, 0 missed. The Network route on its default tab measured 728 frames, p50 99.8 ms, p95 100.5 ms, p99 101.1 ms, max 102.2 ms. The map route adds no frames over the page's own 10 Hz cadence, so the idle map requests no frames of its own. The 10 Hz cadence itself belongs to the Network page and was not isolated further
- `bench_writer` reproduces the high number rather than the recorded 5.43%: 29.0% process CPU per tick (the earlier loaded run showed 31%). It was run with `--test-threads=1`. It is not a build-load artifact: CPU is 91% kernel time and the run wrote 101 GB for a 179 MB database, which points at the VM's storage path under per-tick commits. The 5.43% figure came from the Ryzen physical machine, so the two are not comparable, and this machine was loaded (43-61% machine-wide), so a quiet-disk rerun on physical hardware is still needed before calling it a store regression. The 5 s window cadence roughly halves CPU (14.2%) and bytes written, as designed, and still fails the 2% budget here
- `bench_writer --ignored` without `--test-threads=1` runs both tests concurrently in one process, so each test's process CPU and bytes lines include the other's work; use `--test-threads=1` for a valid reading
- Harness gaps closed for this run: `Measure-WidgetPerf.ps1 -Kind` accepts `network-map` (360 x 180), and `-Page` of `Measure-FramePacing.ps1` and `-Route` of `Measure-UiPerf.ps1` accept `network/map`
- Not run: frame pacing detached pass (stopping the service needs elevation), the 24-4 manual edge and fade check on opaque and glass themes, and the elevated runs

## Widget reflow and effects verification (2026-12-17)

Release builds of the branch `feat/widgets-reflow-network-interfaces` (rebuilt for this run) and of `main` for the grid before column. Machine: the same Xeon Platinum 8168 virtual machine (8 logical cores, RDP session), software rendering only (`Microsoft Basic Render Driver`), installed `ArcaneUplinkAgent` service as the widget feed. One harness ran at a time with no build running; unrelated load was 8-17% of one core throughout (editor, assistant, Docker). Widget runs: `Measure-WidgetPerf.ps1 -Kind full -Counts 0,1 -Repeats 3 -WindowSeconds 20`, renderer chosen with `ICED_BACKEND`. Grid runs: `UPLINK_EFFECTS_SCENE=grid`, `Measure-UiPerf.ps1 -Route resources -Seconds 30 -SettleSeconds 10 -Repeats 2`, theme `glass`, backend tiny-skia (`glass_capable=false`).

| Metric | Budget | Previous (23-24 run) | Now | Verdict |
|---|---|---|---|---|
| Widget `full`, tiny-skia, N=1 CPU / private per widget | <=1% / <=80 MB | 1.23% / 6.7 MB | 2.16% / 6.7 MB (windows 2.47, 2.16, 2.01) | CPU fail, memory pass, 0.9 points above the previous run |
| Widget `full`, wgpu (WARP), N=1 CPU / private per widget | <=1% / <=80 MB | 2.38% / 29.9 MB | 2.94% / 30.1 MB (windows 2.94, 3.79, 2.78) | CPU fail, memory pass, 0.6 points above the previous run |
| Grid scene, `high` tier, visible CPU / peak working set, `main` then branch | <=15% / <=400 MB | n/a | 0.36% / 42.1 MB then 0.21% / 41.3 MB | Pass, no measurable change |
| Grid scene, `high` tier, hidden to the tray, `main` then branch | <=1% | n/a | 0.10% then 0.15% | Pass |
| Grid scene, `low` tier, visible CPU / peak working set, `main` then branch | <=15% / <=400 MB | n/a | 0.26% / 41.5 MB then 0.36% / 42.2 MB | Pass, no measurable change |
| Grid scene, `low` tier, hidden to the tray, `main` then branch | <=1% | n/a | 0.21% then 0.31% | Pass |
| 100k-row table route | no budget | n/a | not run | No harness exists for it |

Findings:

- Widget `full` N=1 rose against the 23-24 run on both renderers (tiny-skia 1.23% to 2.16%, wgpu 2.38% to 2.94%). The run-to-run noise at N=1 is about 0.4 points and the three tiny-skia windows were 2.0-2.5%, so the rise is larger than noise, but the previous run had a different load profile and the header row, reflow layout and per-widget extras landed in between, so the cause is not isolated. N=1 carries the first widget's one-time feed and surface cost; N=4 was not re-measured
- The grid scene numbers on tiny-skia sit at 0.2-0.4% for both builds, which is inside the 0.15 point spread between the two launches of each build. The software adapter is not `glass_capable`, so this run does not show the static-layer cache's effect on a GPU; a hardware wgpu run is still needed to see it
- The widget wgpu rows use the Basic Render Driver (WARP), a software adapter, so they are not a hardware GPU number
- Not run: a 100k-row table route (no harness or route for it exists in `scripts/perf/`), N=4 widget counts, the `gauges` and `network-map` kinds

## Disk refresh in the resource sampler (2026-12-31)

Question: is it worth reading free space less often than disk I/O? Limit set beforehand: only if the disk refresh takes more than 25% of the agent's idle CPU time (1.87% of one core, so about 4.7 ms per 1 s tick)

Measured with `cargo test --release -p uplink-collectors --lib disk_refresh_cpu_time -- --ignored --nocapture` on an idle virtual machine with Windows 11 and one disk, three runs, CPU time per call:

| Refresh | CPU per call |
|---|---|
| Everything, as the sampler does each tick | 0.47-0.48 ms |
| I/O only, disk list read again | 0.32-0.34 ms |
| I/O only, known disks | 0.04 ms |

Result: about 2.6% of the idle CPU time, so the refresh is not split. Machines with many disks and Linux were not measured

## Memory grid widget (2026-12-31)

Release build with the `dev-identity` feature, `Measure-WidgetPerf.ps1 -Kind memory-grid` with its defaults (`-Feed Agent -Counts 0,1,2,4 -Repeats 3 -WindowSeconds 30 -Mode window`), fed by its own `console-agent`. Machine: Xeon Platinum 8168 virtual machine over remote desktop, tiny-skia software renderer. Windows animation effects were off in that session, so "animations on" was forced with `{"version":1,"reduced_motion":"full"}` in the dev app's `ui.json`; the script has no switch for it.

The new figures come from the experiment build (v1.9.0 plus a trial version of the change), not from a build of the finished code. Hardware graphics has not been measured.

| Build, animations | CPU per widget N=1 / N=2 / N=4 | Verdict |
|---|---|---|
| v1.9.0, off | 1.70% / 1.28% / 1.07% | Over the CPU budget |
| v1.9.0, on | 6.28% / 5.43% / 4.92% | Over the CPU budget |
| Experiment build, off | 0.57% / 0.23% / 0.22% | Pass |
| Experiment build, on | 0.72% / 0.32% / 0.30% | Pass |

- Private bytes were 2.7 to 4.6 MB per widget on the experiment build
- v1.9.0 painted all squares again on every reading and every animation frame. The grid now paints a row only when one of its squares changes colour, asks for frames only while squares still have to change, and the shared resource feed does not run while only memory grid widgets are open
- Known exception: with memory use swinging by 1.5 GB every 4 s (artificial load, animations on, N=1) the experiment build used 1.58%, against 7.40% for v1.9.0. That cost is real square changes, and filling once per colour did not lower it
- With a widget that reads the shared feed open beside the memory grid, the feed runs and costs the memory grid about 0.2 points again
- Not measured: hardware graphics, the docked and on-desktop modes, Linux

## Findings that still apply

- Store writer cost is dominated by WAL checkpoint frequency, not per-row overhead. Raising the checkpoint threshold lowers CPU and widens the window of data lost on power failure; the 1,000-page default was chosen on purpose
- Widget cost came from the 1 s feed update re-deriving tiles (each rebuilt sparkline point read the system clock), not from redraws. Keep clock reads out of per-point paths
- Frame subscriptions of a hidden main window must stay off, or motion nobody can see redraws every widget window
- Drive-temperature polling (one storage query per drive every 30 s) and the privileged network collector were not part of the agent numbers

## Not measured

- Linux (`measure-agent.sh`) was written but never run on a Linux desktop
- The widget fallback feed (no agent) on the iced app
- Anything after the storage, process-usage and reports work of the 1.0 cycle

## Overview tile easing on paced canvases (2026-12-23)

Overview gauges, bars and sparklines now ease on paced canvases (`PacedFrame`, `FramePace::for_chart()`) and the Overview no longer asks the shell for its frame stream while tiles ease. `Measure-UiPerf.ps1 -Route overview -Repeats 3 -Seconds 45`, release build, glass theme, tiny-skia (Microsoft Basic Render Driver) over RDP on an 8 core Xeon Platinum 8168 VM, installed service agent.

| Run | Machine state | Visible CPU (median, min-max) | Peak working set | Hidden CPU |
|---|---|---|---|---|
| Before (HEAD without the change) | No `cargo` or `rustc` running when the build finished and the run started | 0.17% (0.14-0.24) | 41.8 MB | 0.24% |
| After | Other agents' `cargo` and `rustc` running during the build, none while sampling; machine-wide CPU 23-32% just before the run | 0.17% (0.17-0.38) | 42.4 MB | 0.07% |

Finding: no measurable change, and this harness cannot show one. `uplink-ui.log` records no pillar route or connection for either run, so the UI stayed disconnected, every tile stayed on its loading skeleton and no tile ever retargeted. The 0.17% is the idle disconnected Overview in both builds. A measurement that exercises tile easing needs a UI connected to a privileged agent (installed service or elevated `uplink-agent console --privileged`) so snapshots arrive at 1 Hz; repeat both builds there before claiming a CPU gain. The change is verified by unit tests only: a retargeted tile eases while `wants_frames` stays false, and paced gauges and bars request the next redraw at the pace interval only while they move.
