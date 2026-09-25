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
| `Measure-EffectsFramePacing.ps1` | Ambient effects scene frame pacing, the display's vsync cadence, and whether the 1s pillar commit disturbs either (item 9-16) | No - it attaches to a window you already launched with the CDP port |
| `Measure-WidgetPerf.ps1` | Per-widget CPU/RSS cost by difference, per kind and mode, at N=0/1/2/4 widgets (item 6-17) | No - it seeds the widget config and restarts the UI itself; see below |
| `../bench-resources.ps1` / `.sh` | Resources sampler CPU only (item 2-1) | No |

`PerfCommon.psm1` holds `Logger`/`ScriptControl`/`MachineState`/`UiProcessSampler`,
shared by `Measure-UiPerf.ps1` and `Measure-WidgetPerf.ps1` via `using module` (not
dot-sourcing - see that file's own doc comment for why PowerShell classes need it). It
is not a script to run on its own.

`CdpDriver.psm1` holds `[WebViewDevTools]` (item 10-4), the reusable Chrome DevTools
Protocol (CDP) driver for a running Arcane Uplink UI's WebView2 host - re-derived from a
scratch-only driver that had previously been rebuilt from scratch three times in a
session scratchpad (see `.claude/memories/repo/driving-the-app.md`). `Measure-WidgetPerf.ps1`
consumes it (for its close-to-tray CDP call) via the same `using module` convention as
`PerfCommon.psm1`; it is also usable on its own from any other script under
`scripts/perf/` - see "Driving the app over CDP" below. It is not a script to run on its
own, and has no dependency on `PerfCommon.psm1`'s own types, so a caller only needs its
own `using module '.\CdpDriver.psm1'` line.

## Driving the app over CDP

`[WebViewDevTools]` (`CdpDriver.psm1`) attaches to a running app's WebView2 Chrome
DevTools Protocol (CDP) port and runs JavaScript in the main window's page context over
`Runtime.evaluate`. Two ways to get the port open:

- **Attach to an app you (or another script) already launched** with the port open:

  ```powershell
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=17845"
  Start-Process target\debug\uplink-ui.exe
  ```

- **Launch it yourself** with `[WebViewDevTools]::LaunchWithCdp($exePath, $port)`, which
  sets the same environment variable and returns the launched `Process` (`-PassThru`) so
  the caller owns its lifetime - the same pattern
  `[WidgetProcessController]::StartUi` (`Measure-WidgetPerf.ps1`) uses.

Either way, evaluate an expression in the main window and get its decoded value back
with the one entry point, `[WebViewDevTools]::EvaluateOnMainWindow($port, $expression,
$timeoutSeconds)`:

```powershell
using module '.\CdpDriver.psm1'

$value = [WebViewDevTools]::EvaluateOnMainWindow(17845, "document.title", 30)
```

It polls for the CDP port and the main-window target (not a widget window - see
`[WebViewDevTools]::SelectMainWindowTarget`'s own doc comment) for up to
`$timeoutSeconds`, then evaluates `$expression` (awaiting its promise, if any) and
returns the decoded value. **A thrown JS error never comes back looking like a normal
result** - it throws instead, with the JS exception's own description, the same as any
other CDP-level failure (a protocol error, a transport failure, or no main-window target
found within the timeout). Wrap the call in `try`/`catch` if the caller needs to handle
that case rather than let it propagate.

**Run the launcher shell non-elevated.** WebView2 (Runtime 150+) deliberately ignores
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` (and other user-scoped CDP overrides) for an
elevated host process, by design (MicrosoftEdge/WebView2Feedback#5640, #5718) - an
elevated run never opens the port, no matter how long a caller waits. Both
`LaunchWithCdp` and `EvaluateOnMainWindow` check `[WebViewDevTools]::IsElevated()`
themselves and throw immediately with this explanation, rather than let a caller
discover it only after a "no CDP target found" timeout that looks identical to a slow
race but never resolves.

For the lower-level pieces (`Evaluate`, `ParseEvaluateResponse`, request/response id
correlation, target selection from a raw `/json` list) - useful when a caller wants to
inspect a raw CDP response itself instead of only the decoded value, or needs to handle
a transport failure differently from a JS exception - see `CdpDriver.psm1`'s own class
doc comments, and `scripts/perf/tests/CdpDriver.Tests.ps1` for worked examples against
synthetic CDP responses. `Measure-EffectsFramePacing.ps1` (below) still carries its own
separate, private `[CdpEvaluator]` - it predates this module and has not been migrated
to it.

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
  elevated shell, item 18-1, or the installed service) sampled separately;
  this script does not do that yet.
- **Machine state.** Every run records CPU model, core count, machine-wide CPU
  during the window and the top CPU consumers. A number taken while `cargo` is
  building is not a valid number - discard it rather than reporting it.

The `load` scenario generates process churn plus loopback TCP traffic and
reports the transfer rate it actually achieved. It is **not** the 1 Gbps
network-attribution test, which needs `iperf3` against a second host (or a
link that can sustain it) plus a privileged agent.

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

CPU and RSS are observable from outside the process; **scroll smoothness and
legibility are not**, and neither is the internal FPS the app samples for its
own tier switching (`ui/src/design/effects/tier/FpsSampler.ts`), which it
never exposes to a native caller. Judge those from the WebView devtools
performance panel during the same window, and record the reading next to the
script's JSON.

Frame pacing itself is covered, by `Measure-EffectsFramePacing.ps1` (item
9-16). Launch the app with the CDP port open, from a **non-elevated** shell:

```powershell
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=17845"
Start-Process target\debug\uplink-ui.exe
powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-EffectsFramePacing.ps1 -Route /resources -Label before
```

It reports the scene's frame interval percentiles, the same percentiles split
by whether the interval contained a React commit, and the number of uPlot
chart rebuilds (`<canvas>` constructions), which should be 0 in steady state.
A debug `uplink-ui` needs `--features tauri/custom-protocol` to serve the
production bundle instead of the dev server. A release build refuses an
*unelevated* console-mode agent, but accepts an *elevated* one
(`console --privileged`, item 18-1) - its pipe owner is
`BUILTIN\Administrators`, which `windows_server_owner_trusted` trusts
unconditionally. Use either the debug UI build with a plain console agent, or
any UI build with an elevated `console --privileged` agent, when live data
matters.

## Measure widgets (item 6-17)

Unlike the UI-wide budgets above, this one **can** be driven end to end - the
input is a config file, not clicking through the app:

```powershell
pnpm --dir ui tauri build --no-bundle   # or `cargo xtask build --release` - both embed the
                                         # frontend into target/release/uplink-ui.exe
cargo xtask agent   # or let the script start its own scratch one automatically
powershell -ExecutionPolicy Bypass -Command "& 'scripts/perf/Measure-WidgetPerf.ps1' -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3"
```

**Close your own running `uplink-ui` first.** The script checks for an already-running
uplink-ui/Arcane Uplink process before it launches anything and aborts immediately if it
finds one, rather than measure the wrong process or fight it for the same WebView2
user-data directory (a diagnostic defect found by a 2026-09-19 investigation: the script
used to bind to whichever uplink-ui process it found by name anywhere on the machine, and
force-kill every one of them between measurements, regardless of who started it - a
developer's own running app, a leftover from a previous run, or another agent's own launch
could be killed out from under them, or silently measured instead of this run's own
process). The script now only ever binds to, and only ever stops, the exact process it
itself launched (via `Start-Process -PassThru`), plus that process's own WebView2
descendants - never anything else with a matching name. If you get the "already running"
error, close your own uplink-ui (or its tray icon) and re-run.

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

**Enabling close-to-tray this way now persists a setting, not just a webview preference**
(2026-09-20 defect). `set_close_to_tray_enabled` used to only ever touch the webview's own
`localStorage`, so a run that called it left nothing behind once the process exited. It now
writes through to the host-owned `<app config dir>/tray.json`
(`ui/src-tauri/src/tray_settings.rs`), so without a fix every run of this script would
silently leave the operator with close-to-tray enabled, whether or not that was their own
preference. `tray.json` gets the identical backup/restore guarantee `widgets.json` already
had - backed up before this script's own first write, restored byte-identically on success
and on failure, and (if it did not exist before this run) removed again rather than left
behind as an empty or default file - through the same `[FileBackup]` class both files now
share (`scripts/perf/Measure-WidgetPerf.ps1`).

Confirming the hide itself is also more careful than a single check. The old confirmation
treated "window handle still exists and `IsWindowVisible` is false" as proof the window had
been hidden to the tray - but Win32's `DestroyWindow` hides a window before destroying it,
so a window on its way out during a real app quit satisfies that exact condition for an
instant too. `[HideToTrayConfirmation]` now requires that observation to still hold after a
short settle delay - same window handle, process still alive, Win32 `IsWindow` still valid,
still not visible - before trusting it; a window merely hidden to the tray stays that way
indefinitely, while a window on its way out fails at least one of those checks within the
delay. A failed confirmation aborts loudly at the hide step itself, not 30+ seconds later as
a misleading "exited during the sampling window" failure.

It samples the whole process tree's total CPU, private bytes and working set per N, plus a
per-process breakdown of every WebView2 process by Chromium role. Two methodology defects
found by a read-only analysis of a completed run's result JSONs (2026-09-20) changed how
the per-widget number is computed and which windows count towards it - see below.

### Primary metric: direct per-renderer measurement

The **budgeted per-widget number is now a direct measurement**, not a division. WebView2
gives every open window (the hidden main window, plus each open widget) its own renderer
process, so a clean window's renderer count is exactly N+1, and each renderer's own private
bytes/CPU is directly attributable to the window that owns it - no shared-process division,
no noise from `gpu-process`/`browser`/`utility` movement.

This replaces the old `(total(N) - total(prevN)) / (N - prevN)` tree-difference marginal as
the primary number, because that division put 100% of any *independent* movement in the
shared processes into the "per-widget" figure at the N1->N2 step (divisor 1) and only half
of it at N2->N4 (divisor 2) - noise, not a real difference in cost. A single real run
measured the same `full` N1-vs-N2 marginal at 0.36% CPU/widget on 2026-09-19 and 1.35% on
2026-09-20 with unchanged code, and separately reported `full` N=2 at 1.35% CPU/widget
(FAIL) but N=4 at 0.415% (PASS), and `compact-vertical` N=2 at 89.3 MB/widget (FAIL) but N=4
at 24.8 MB (PASS) - all from the same low-divisor effect, not a genuine improvement at
higher N.

`[RendererCostAnalyzer]` (in `Measure-WidgetPerf.ps1`) computes, per window: the
renderer-role rows from the process breakdown, asserting the count is exactly N+1 (a
mismatch is logged loudly and that window's renderer readings are excluded, never silently
misattributed - see its own doc comment on why this is load-bearing); each renderer's
private bytes and CPU; and, per N, the median and min-max spread. The **pooled** figure
across every measured N is what gets checked against the budget (<=80MB private, <=1% of
one core) and is the PASS/FAIL verdict a reader should trust.

**Caveat**: a renderer's private bytes exclude its window's share of the shared
browser/GPU/utility processes, so this is the per-widget *marginal* cost of one more
widget, not the whole app's cost - which is exactly what the <=80MB per-widget budget means
(user decision, 2026-09-19; see `docs/performance/budget-verification.md`'s "Widget budget"
section for that wording).

The old tree-difference marginal is still computed and printed, labelled a **cross-check**
that carries shared-process noise - not the number to act on. When the pooled per-renderer
verdict and a tree-difference marginal disagree about PASS/FAIL, the script says so
explicitly (`DISAGREEMENT: ...`) rather than only reporting one. The one-time shared-feed
startup cost (not charged to any single widget) is still derived from the tree-difference
numbers as before, since it needs the whole-tree total to isolate.

Working-set RSS is still printed alongside as information only, because WebView2 shares its
browser/GPU processes' working set across every window in the same app, so an amortised RSS
number is not attributable to one widget the way private bytes is.

### Contaminated windows

A sampling window can be contaminated by unrelated system load: in one real run, two of
three `full` N=4 windows had `brave` (10-12% of one core) and `claude` (19-23%) active, and
that is exactly where app CPU spiked from ~5.2% to 15.0% and `gpu-process` private bytes
jumped 198.6 -> 274.0 MB. The median-of-3 silently picked the contaminated window.

`[ExternalLoadAnalyzer]` diffs a start/end snapshot of every process on the machine around
each window (excluding the app's own tree and the script's own PowerShell process). Its
first version flagged a window whenever that external load exceeded a fixed absolute
percentage, which turned out to be the wrong design: a live probe on this codebase's own
measuring machine, a normal developer desktop at rest, found ordinary always-on background
apps (a tray widget engine, a chat client, a game launcher, an editor) summing to a *steady*
15-16% of one core continuously - every window on that machine got flagged, and no N could
ever be measured, while the app itself measured a consistent 0.6-0.8% of one core across
those same windows. Steady background load never corrupted anything; what corrupted the
`brave`/`claude` run above was a *change in conditions between windows of the same N* - so
the rule now targets variance against **this run's own baseline**, not an absolute number:

- **`-ExternalLoadDeviationThresholdPercent`** (default **10.0** points of one logical
  core): a window is excluded when its external load departs from the median external load
  across every window in the run by more than this many points. The live probe above found
  ~1 point of window-to-window jitter around a steady 15-16% baseline, while the
  `brave`/`claude` episode added roughly an extra 35 points on top of whatever the baseline
  was - 10 points sits well above ordinary jitter and well below a genuine excursion, with
  margin either way. **Honest limitation**: if the whole run is uniformly busy from start to
  end, no window departs from the run's own baseline, so this check alone reports the run as
  clean-looking even though it is degraded throughout.
- **`-ExternalLoadAbsoluteCeilingPercent`** (default **50.0**% of one logical core): an
  absolute safety net alongside the deviation check, for the pathological case the relative
  rule above cannot see - the whole machine loaded throughout the run (e.g. pinned by a
  build), where every window looks alike and there is no internal outlier. 50% is more than
  3x the steady 15-16% baseline above (so it will not fire on a normal desktop's idle hum)
  while still comfortably under what an actively-compiling core commonly shows (100%+).

Because a relative rule needs every window in the run before it can judge any one of them,
the exclusion decision is made once, at the very end of the run, over every window's raw
external-load reading (`[WidgetBudgetReport]::FinalizeExternalLoadExclusions`). Each window
is judged *provisionally* against the absolute ceiling alone as it is captured (the run's own
baseline does not exist until every N has been sampled), and that provisional decision is
kept in the JSON as `provisionalIsContaminated` even after the final decision overwrites
`isContaminated` - so the JSON always says which judgment is which, never a stale field. The
top-level `externalLoadFinalized` flag says whether that final judgment has run yet; it is
still `false` in a partial (mid-run-failure) result, in which case `isContaminated` equals
`provisionalIsContaminated` for every window. Each window's JSON also carries
`baselineExternalCpuPercentOfOneCore` and `deviationFromBaselinePercent`, so a saved run can
be re-judged later without re-measuring anything live. A flagged window is excluded from
**every** median - both the direct per-renderer figure and the tree-difference cross-check -
and logged by name with the offending processes, e.g.:

```
N=4: excluding a contaminated window (51% external CPU of one core, 35 point(s) above this run's 16% baseline (> 10pt deviation threshold, or > 50% absolute ceiling)) - offending process(es): claude (19.4%), brave (11.1%)
```

If fewer than 2 clean windows remain for an N (after the final judgment), that N is reported
as **NOT MEASURED** - never as 0, never as a pass (this codebase's rule: unknown is never 0
and never a pass) - along with what was excluded and why. Re-run that N, ideally with less
background load. The script also prints a short warning at the very start of a run, but only
when something already exceeds the absolute ceiling - a normal desktop's idle background
apps will not trigger it; only something genuinely heavy (e.g. an active build) will. That
warning cannot see a heavy load that starts only after its 2-second probe, and if the machine
stays uniformly loaded for the whole run afterwards, the run's own relative check cannot see
it either - a quiet-looking probe does not guarantee a clean run.

### Agent start failures

Unless `-SkipAgent` is passed, this script starts its own scratch `uplink-agent.exe`
against a data directory that is now freshly stamped per run (`target/perf/widget-agent-data-<random>`,
deleted again once the run finishes) rather than a fixed, reused one. The fixed path used
to let a differently-versioned build reopen another build's database and fail with
`rusqlite_migration`'s own "migration number too high" (visible in
`uplink-agent-fatal.log`) - a stamped-per-run directory means that can no longer happen.

Separately, `EnsureAgent` now actually checks that the agent it started stayed running,
instead of sleeping 3 seconds and assuming success. If it did not, the run continues on the
in-process fallback route (a legitimate thing to measure, already reported via
`expectedFeedRoute` - see `WidgetRunPreflight`), but the failed start is reported loudly:
printed to the console and recorded as `agentStartFailed`/`agentStartFailureReason` on the
saved JSON's `machine` object, along with whatever `uplink-agent-fatal.log` said. This
codebase's rule is that a silent fallback which changes what is being measured must be
reported, never assumed - a run that silently measured the fallback route because its own
agent failed to start used to be indistinguishable from a run that never intended to start
one at all.

### Partial results

Each N's results are flushed to the output JSON as soon as that N finishes (`partial: true`
in the JSON until the whole run completes, then `false`), not only at the very end - so if a
later N fails mid-run, every N measured so far is still on disk and usable instead of lost
with the run. The operator's original `widgets.json` and `tray.json` are always restored
afterwards, and every process this script itself starts (`uplink-ui`, its WebView2 children,
and a scratch agent if it started one) is stopped before it exits, including on failure -
never any other uplink-ui process on the machine, per the precondition check above.

If a sampling window fails mid-run, the error now says which of two things happened instead
of guessing "did the app exit?": either `uplink-ui`'s host process actually exited (with its
exit code, if one could be obtained) or something else threw while sampling (with that
exception's own message). An exit code that cannot be read is reported as unknown, never as
a made-up number.

`-Kind` is `full`, `compact-horizontal` or `compact-vertical`
(`ui/src/features/widgets/registry/`); `-Mode` is `window`, `always-on-top` or
`on-desktop`. Repeat per kind/mode combination of interest.

## Output

All results land in `target/perf/results/` (already gitignored via `/target/`)
as one JSON per invocation, containing machine state, per-window samples, and
the median/spread printed at the end. Copy the numbers you intend to keep into
the results doc - `target/` is disposable.
