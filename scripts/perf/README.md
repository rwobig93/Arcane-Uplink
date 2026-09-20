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
| Widget, per open widget (item 6-17) | <=80MB private bytes delta, <=1% of one core at a 1s update |

## Scripts

| Script | Measures | Needs a human? |
|---|---|---|
| `Measure-AgentPerf.ps1` / `measure-agent.sh` | Agent CPU, RSS and store growth, idle and under generated load | No |
| `Measure-AgentThreadCpu.ps1` | Idle agent CPU decomposed by OS thread (item 4-13) - no elevation needed, unlike ETW/WPR CPU sampling, which failed unelevated when tried for this item | No |
| `Measure-UiPerf.ps1` / `measure-ui.sh` | UI process-family CPU and RSS, per effects tier and visibility state | Yes - see below |
| `Measure-WidgetPerf.ps1` | Per-widget CPU/RSS cost by difference, per kind and mode, at N=0/1/2/4 widgets (item 6-17) | No - it seeds the widget config and restarts the UI itself; see below |
| `../bench-resources.ps1` / `.sh` | Resources sampler CPU only (item 2-1) | No |

`PerfCommon.psm1` holds `Logger`/`ScriptControl`/`MachineState`/`UiProcessSampler`,
shared by `Measure-UiPerf.ps1` and `Measure-WidgetPerf.ps1` via `using module` (not
dot-sourcing - see that file's own doc comment for why PowerShell classes need it). It
is not a script to run on its own.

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

## Measure widgets (item 6-17)

Unlike the UI-wide budgets above, this one **can** be driven end to end - the
input is a config file, not clicking through the app:

```powershell
pnpm --dir ui tauri build --no-bundle   # or `cargo xtask build --release` - both embed the
                                         # frontend into target/release/uplink-ui.exe
cargo xtask agent   # or let the script start its own scratch one automatically
powershell -ExecutionPolicy Bypass -Command "& 'scripts/perf/Measure-WidgetPerf.ps1' -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3"
```

The UI exe must embed its frontend: only a bare `cargo build -p uplink-ui` (no
`tauri/custom-protocol` feature) loads `http://localhost:1420`, so without a running dev
server every window is an error page and no widget is rendered - `cargo xtask build`
(item 7-6) embeds the frontend too, but into `target/debug/uplink-ui.exe`; this script
prefers `target/release`. The script refuses to run against a non-embedded exe. A release
UI also only trusts a SYSTEM/Administrators agent, so from a non-elevated shell with no
`ArcaneUplinkAgent` service the widget feed runs the in-process fallback collectors
inside `uplink-ui` - the script warns and records `expectedFeedRoute` in the JSON.

Each sampling window also records a per-process breakdown (`processes`: host exe plus
every WebView2 process by `--type=` role - browser, gpu-process, renderer, utility
sub-type - with its CPU, working-set RSS and private bytes) and which app windows were
visible (`windows`), so a cost can be attributed to the host, the renderer or the GPU
process. Private bytes is what the memory budget is measured against (see below), not
working-set RSS.

`-Counts` accepts either invocation shape and is parsed the same way for both by
`[WidgetCountsParser]::Parse` (`scripts/perf/Measure-WidgetPerf.ps1`):

```powershell
# -Command (or typed directly at a PowerShell prompt): a real array literal
powershell -ExecutionPolicy Bypass -Command "& 'scripts/perf/Measure-WidgetPerf.ps1' -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3"

# -File (an external shell invocation): the same 0,1,2,4 works too now - it
# is parsed as a comma-separated string, not left to PowerShell's own array
# binding for an [int[]] parameter
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3
```

Historically, `-File`'s shape (`-Counts 0,1,2,4` arrives as the single literal string
`"0,1,2,4"`, since commas are not argument separators on a command line) broke a
`[int[]]$Counts` parameter: PowerShell's own numeric coercion read that string as one
thousands-grouped number (`124`), not a four-element array, and a real run silently
opened 124 widget windows (130 WebView2 processes, ~12 GB RSS) before failing later for
an unrelated reason. `-Counts` is now typed `[string[]]`, and `[WidgetCountsParser]::Parse`
explicitly re-splits every element on comma, trims, validates each is a whole number
**0-16** (this is a budget harness, not a stress test - a bad value is rejected before
anything launches), dedupes and sorts, and requires a `0` baseline to be present (every
per-widget number is measured against it) - both shapes above land on the same validated
`[int[]]`.

For each widget count N it backs up the real `<app config dir>/widgets.json`
(`ui/src-tauri/src/widgets/config.rs`), writes N widgets of `-Kind`/`-Mode`, restarts
`uplink-ui`, hides the main window via the app's own close-to-tray path (item 7-1's
WebView2 `SetIsVisible` fix only applies there - a raw `ShowWindow(SW_HIDE)` would bypass
it): it enables close-to-tray over WebView2's CDP debugging port, then posts `WM_CLOSE`
to the window so `ui/src-tauri/src/tray.rs`'s close guard hides it, failing loudly if the
app exits instead (see the script's `.NOTES`). **An elevated (Administrator) shell cannot
use this path at all** - the WebView2 Runtime (observed from Runtime 150 onward)
deliberately ignores the `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` environment variable this
script sets (and other user-scoped CDP overrides) for an elevated host process, by design
(MicrosoftEdge/WebView2Feedback#5640, #5718) - not a bug in this script. The script checks
for elevation before launching anything and aborts immediately with that explanation, and
also aborts if close-to-tray fails for any other reason mid-run, rather than silently
falling back to measuring with the main window visible the way a real run once did (it
also printed "no N=0 baseline was measured" at the end of that run, because the count
misparse above meant N=0 was never one of the 124 windows it opened). Pass
`-AllowVisibleMainWindow` to measure with the main window visible on purpose instead of
aborting - every N's numbers (including the N=0 baseline) will then include the
visible-window cost, not the hidden-tray cost this harness otherwise measures.

It then samples the whole process tree's total CPU, private bytes and working set per N,
and reports two separate numbers per the widget budget's shared-feed-vs-per-widget split
(user decision, 2026-09-19; see `docs/performance/budget-verification.md`'s "Widget
budget" section):

- **Marginal per-widget cost** - `(total(N) - total(prevN)) / (N - prevN)` against the
  previous *measured*, already-nonzero N (e.g. N=2 against N=1, N=4 against N=2) - this is
  the budgeted per-widget number (<=80MB private bytes, <=1% of one core), because both
  totals in the subtraction already include one running copy of the widgets' shared
  once-per-second feed.
- **One-time shared-feed startup cost** - the first non-baseline N's raw delta from N=0,
  minus what the marginal above says that many widgets should have cost on their own. Not
  charged to any single widget's budget, reported separately. Needs at least two
  non-baseline counts (so a marginal exists to subtract) - with only one, the script says
  so rather than guessing.

The old `(total(N) - total(0)) / N` division is still printed alongside, labelled info
only - it over-states the per-widget cost at low N because it still carries the one-time
feed startup (which is also why it visibly falls as N rises in every real measurement
taken so far). Private bytes is the pass/fail metric; working-set RSS is printed alongside
as information only, because WebView2 shares its browser/GPU processes' working set across
every window in the same app, so an amortised RSS number is not attributable to one widget
the way private bytes is. The operator's original `widgets.json` is always restored
afterwards, and every process this script starts (`uplink-ui`, its WebView2 children, and
a scratch agent if it started one) is stopped before it exits, including on failure.

`-Kind` is `full`, `compact-horizontal` or `compact-vertical`
(`ui/src/features/widgets/registry/`); `-Mode` is `window`, `always-on-top` or
`on-desktop`. Repeat per kind/mode combination of interest.

## Output

All results land in `target/perf/results/` (already gitignored via `/target/`)
as one JSON per invocation, containing machine state, per-window samples, and
the median/spread printed at the end. Copy the numbers you intend to keep into
the results doc - `target/` is disposable.
