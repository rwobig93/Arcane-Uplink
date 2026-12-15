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

## Findings that still apply

- Store writer cost is dominated by WAL checkpoint frequency, not per-row overhead. Raising the checkpoint threshold lowers CPU and widens the window of data lost on power failure; the 1,000-page default was chosen on purpose
- Widget cost came from the 1 s feed update re-deriving tiles (each rebuilt sparkline point read the system clock), not from redraws. Keep clock reads out of per-point paths
- Frame subscriptions of a hidden main window must stay off, or motion nobody can see redraws every widget window
- Drive-temperature polling (one storage query per drive every 30 s) and the privileged network collector were not part of the agent numbers

## Not measured

- Linux (`measure-agent.sh`) was written but never run on a Linux desktop
- The widget fallback feed (no agent) on the iced app
- Anything after the storage, process-usage and reports work of the 1.0 cycle
