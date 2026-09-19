# Performance budget harness (item 4-4)

Audience: maintainers measuring Arcane Uplink against its stated performance
budgets. Results and analysis live in
[`docs/performance/budget-verification.md`](../../docs/performance/budget-verification.md).

Budgets under test:

| Scenario | Budget |
|---|---|
| Agent idle | <=2% CPU, <=80MB RSS |
| Agent under ~1 Gbps attributed traffic | <=3% CPU |
| UI visible dashboard | <=15% of one core, <=400MB RSS |
| UI hidden / tray | <=1% CPU |
| Store writer, 2000 series/s | <=2% CPU |
| Database growth at default retention | <=500MB |

## Scripts

| Script | Measures | Needs a human? |
|---|---|---|
| `Measure-AgentPerf.ps1` / `measure-agent.sh` | Agent CPU, RSS and store growth, idle and under generated load | No |
| `Measure-AgentThreadCpu.ps1` | Idle agent CPU decomposed by OS thread (item 4-13) - no elevation needed, unlike ETW/WPR CPU sampling, which failed unelevated when tried for this item | No |
| `Measure-UiPerf.ps1` / `measure-ui.sh` | UI process-family CPU and RSS, per effects tier and visibility state | Yes - see below |
| `../bench-resources.ps1` / `.sh` | Resources sampler CPU only (item 2-1) | No |

The store writer budget is a Rust integration test, not a script here:

```powershell
cargo test -p uplink-store --test bench_writer -- --ignored --nocapture
```

Run it in `--release` as well as debug - the two differ by roughly 6x, and
debug numbers are not a product measurement. See the results doc.

## Measure the agent

```powershell
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1
```

Starts `uplink-agent console` against a scratch data dir, warms up, samples
for 60s, repeats 3 times per scenario, and writes JSON to
`target/perf/results/`. Build the agent first (`cargo build -p uplink-agent`).

Two things change what this measures, and both are recorded in the JSON:

- **Elevation.** The Windows network collector opens a privileged ETW session
  and needs Administrator or Performance Log Users
  (`crates/uplink-collectors/src/network/windows/etw.rs:322`). Unelevated, it
  reports Unavailable and its cost is simply absent. Run an elevated shell for
  a full-collector number.
- **Machine state.** Every run records CPU model, core count, machine-wide CPU
  during the window and the top CPU consumers. A number taken while `cargo` is
  building is not a valid number - discard it rather than reporting it.

The `load` scenario generates process churn plus loopback TCP traffic and
reports the transfer rate it actually achieved. It is **not** the 1 Gbps
network-attribution test, which needs `iperf3` against a second host (or a
link that can sustain it) plus an elevated agent.

## Measure the UI

The UI budgets need a real WebView2/WebKitGTK render, so these scripts sample
an app a human has already launched and set up. They cannot launch it, drive
it, or set the effects tier.

1. Build and start the app: `cargo xtask build` then launch the bundled app,
   or `cargo xtask dev` for a dev build.
2. Pin the effects tier: **Settings -> Theme -> effects tier**, choose Full,
   Reduced or Minimal (not Auto, unless you are deliberately measuring
   auto-detection). The app remounts its WebGL context on change.
3. Navigate to the route under test and leave it in the foreground.
4. Sample it:

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Tier full -State visible -Route resources
   ```

5. For the hidden/tray budget, minimise or close-to-tray, then:

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Tier full -State hidden -Route resources
   ```

Repeat step 4 once per tier. `-Tier` only labels the output - the script has
no way to read or change the tier the app is using, because it is held in the
WebView's `localStorage` (`ui/src/app/store/uiStore.ts`).

### What these scripts cannot tell you

CPU and RSS are observable from outside the process; **frame rate, scroll
smoothness and legibility are not**. The app samples FPS internally
(`ui/src/design/effects/tier/FpsSampler.ts`) but does not expose it to a
native caller. For FPS and dropped frames, use the WebView devtools
performance panel during the same window, and record the reading next to the
script's JSON.

## Output

All results land in `target/perf/results/` (already gitignored via `/target/`)
as one JSON per invocation, containing machine state, per-window samples, and
the median/spread printed at the end. Copy the numbers you intend to keep into
the results doc - `target/` is disposable.
