# Performance budgets

Audience: maintainers who check Arcane Uplink against its performance budgets or change code that is on a hot path (the store writer, collectors, the app's redraw and widget feed).

The measured results below are historical. They were taken during development before 1.0 and were not re-measured for 1.0, so quote them as a record of what was true then, not as a statement about the shipped build.

## Budgets

| Scenario | Budget |
|---|---|
| Agent idle | <=2% of one core, <=80 MB RSS |
| Agent under about 1 Gbps attributed traffic | <=3% CPU |
| Store writer, 2000 series/s | <=2% CPU |
| Database growth at default retention | <=500 MB |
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
```

Rules that keep a number valid:

- Measure on an otherwise idle machine and discard a run that overlapped a build. Each result JSON in `target/perf/results/` records the machine state (CPU model, elevation, machine-wide CPU, top consumers)
- Use release builds for the store writer; debug differs by roughly 6x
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
| Database growth | <=500 MB | 3.48 MB/h raw growth | No steady-state verdict; needs a run long enough for retention to engage |
| UI visible, Resources route | <=15% CPU, <=400 MB | 3.99% CPU, 44.3 MB peak working set | Pass |
| UI hidden to the tray | <=1% | 0.64% (one launch read 2.11%) | Pass |
| Widget CPU per widget, agent feed, `full` kind | <=1% | 0.47-0.94% in every window mode (N = 1 and 3), after fixing per-point clock reads in the feed update | Pass |
| Widget private bytes per widget | <=80 MB | about 1-2 MB | Pass |
| Disk scan throughput and memory | see budgets | Not measured | Harness added later: `Measure-DiskScan.ps1` |

Frame pacing on the `tron` theme with effects tier `high` (Overview route, agent attached): p50 15.0 ms, p95 33.6 ms, p99 34.1 ms, max 45.6 ms over 3304 frames. A detached baseline was not taken. Compare p95, p99 and max across runs, not the missed-frame share, which the 1.5x-median rule inflates.

## Findings that still apply

- Store writer cost is dominated by WAL checkpoint frequency, not per-row overhead. Raising the checkpoint threshold lowers CPU and widens the window of data lost on power failure; the 1,000-page default was chosen on purpose
- Widget cost came from the 1 s feed update re-deriving tiles (each rebuilt sparkline point read the system clock), not from redraws. Keep clock reads out of per-point paths
- Frame subscriptions of a hidden main window must stay off, or motion nobody can see redraws every widget window
- Drive-temperature polling (one storage query per drive every 30 s) and the privileged network collector were not part of the agent numbers

## Not measured

- Linux (`measure-agent.sh`) was written but never run on a Linux desktop
- The widget fallback feed (no agent) on the iced app
- Anything after the storage, process-usage and reports work of the 1.0 cycle
