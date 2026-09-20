using module '.\PerfCommon.psm1'

<#
.SYNOPSIS
	Measures the CPU and memory a desktop widget window family (item 6-13/6-14)
	adds to the Arcane Uplink UI process tree, against item 6-17's per-widget
	budget (<=80MB private bytes delta, <=1% of one core at a 1s update - see
	docs/performance/budget-verification.md's "Widget budget" section for the
	private-bytes-vs-working-set reasoning).

.DESCRIPTION
	Widget windows are extra `msedgewebview2.exe` processes that
	scripts/perf/Measure-UiPerf.ps1's [UiProcessSampler] already discovers by
	bundle identifier - it cannot tell one window's subprocess apart from
	another's. So this script measures by difference instead of by process:
	it seeds `<app config dir>/widgets.json` (ui/src-tauri/src/widgets/config.rs)
	with exactly N widgets of one kind/mode, restarts the UI, samples the
	*whole* process tree's total CPU, private bytes and working set with the
	main window hidden to the tray (as Measure-UiPerf.ps1's own hidden-state
	budget does), repeats for N = 0, 1, 2 and 4, and reports
	(total(N) - total(0)) / N as the per-widget cost - separately for private
	bytes (each process's own memory, not shared with any other process) and
	for working-set RSS. Private bytes is the pass/fail metric against the
	80MB budget; RSS is reported alongside as information only, because
	WebView2 shares its browser/GPU processes' working set across every
	window in the same app, so an amortised RSS number is not attributable to
	one widget the way private bytes is. It also means the per-widget private
	bytes cost is expected to fall as N rises, not stay constant.

	The user's real widgets.json is backed up before the first write and
	restored afterwards (even on failure), so running this never loses a
	real widget layout. The same now applies to `<app config dir>/tray.json`
	(`ui/src-tauri/src/tray_settings.rs`): the hide-to-tray step below
	persists close-to-tray there (it used to be a webview-only `localStorage`
	preference this script's own change never touched), so without this the
	operator's real close-to-tray preference was silently left enabled after
	every run - see [FileBackup]'s own doc comment. The UI process (and its
	WebView2 children) is stopped and restarted once per N so each
	measurement starts from a clean, cold process tree - never left running
	when the script exits.

	Three operational defects were found while diagnosing an unrelated
	product bug (2026-09-20) and are fixed here:

	- The side-effect above (persisted close-to-tray) - see [FileBackup].
	- The hide-to-tray confirmation could false-positive: Win32's
	  `DestroyWindow` hides a window (`ShowWindow(SW_HIDE)`) *before*
	  destroying it, so a window on its way out during a real app quit
	  transiently satisfies the exact "handle still exists, `IsWindowVisible`
	  false" condition the old check treated as proof of a successful hide to
	  the tray - which is why a real app-quit bug surfaced 30+ seconds later
	  as a misleading "exited during the sampling window" instead of being
	  caught immediately here. [HideToTrayConfirmation] (used by
	  `Close-ArcaneUplinkWindowToTray` below) now requires a candidate
	  observation to still hold - same window handle, still alive, still a
	  valid window per Win32 `IsWindow`, still invisible - after a short
	  settle delay before trusting it; a window that is merely hidden to the
	  tray stays exactly that way indefinitely, while a window on its way out
	  fails at least one of these within the delay.
	- `EnsureAgent` did not notice when the scratch agent it tried to start
	  failed to come up (observed cause: `target\dev-agent\uplink-agent.exe`
	  against a stale `target\perf\widget-agent-data` left behind by a
	  differently-versioned build, failing with rusqlite_migration's
	  "migration number too high" - the scratch dir is now freshly stamped
	  per run instead of fixed and reused, mirroring
	  `Measure-AgentPerf.ps1`'s own `AgentHarness`), so the run proceeded
	  with no agent at all and reported numbers as if the agent route were
	  simply unavailable by configuration. `EnsureAgent` now verifies the
	  process stayed up (see [AgentStartupCheck]) and, when it did not, logs
	  why loudly and records `agentStartFailed`/`agentStartFailureReason` on
	  the saved JSON's `machine` object - the run still continues on the
	  in-process fallback route (a legitimate thing to measure, already
	  reported via `expectedFeedRoute`), but the failed start itself is never
	  silent.

	Two methodology defects were found by read-only analysis of a completed
	run's result JSONs (2026-09-20) and are fixed here rather than worked
	around by hand:

	- The tree-difference marginal above divides shared-process (browser,
	  gpu-process, utility) movement by however many widgets separate the two
	  totals, so at the N1->N2 step (divisor 1) 100% of any independent
	  movement in those shared processes lands in the "per-widget" number,
	  while at N2->N4 (divisor 2) the same movement is halved - noise, not a
	  real difference in cost, and it produced a same-code CPU/widget swing
	  from 0.36% to 1.35% between two runs a day apart. [RendererCostAnalyzer]
	  adds a **direct** measurement instead: WebView2 gives every open window
	  its own renderer process, so the renderer count is exactly N+1 (the
	  hidden main window plus each open widget), and each renderer's own
	  private bytes/CPU is directly attributable to the window that owns it -
	  no shared-process noise, no division. The pooled per-renderer figure
	  across every N is the primary number checked against the budget; the
	  tree-difference marginal is kept and printed as a cross-check. Caveat: a
	  renderer's private bytes exclude its window's share of the shared
	  browser/GPU/utility processes, so this is the per-widget *marginal* cost
	  of one more widget, not the whole app's cost - which is exactly what the
	  <=80MB per-widget budget means (see docs/performance/budget-
	  verification.md's "Widget budget" section for the user's 2026-09-19
	  wording accepting shared overhead outside the per-widget number).
	- `topProcesses` was recorded but never used to detect a window
	  contaminated by unrelated system load. [ExternalLoadAnalyzer] diffs a
	  start/end snapshot of every other process (excluding this app's own
	  tree and this script's own PowerShell process) around each window and
	  logs the offending processes by name. Its first version (2026-09-20)
	  flagged a window whenever that external load exceeded a fixed absolute
	  percentage - which turned out to be the wrong design: a live probe on
	  this codebase's own measuring machine, a normal developer desktop at
	  rest, found ordinary always-on background apps (a tray widget engine, a
	  chat client, a game launcher, an editor) summing to a *steady* 15-16% of
	  one core continuously, so every window was flagged and no N could ever
	  be measured - while the app itself measured a consistent 0.6-0.8% of one
	  core across those same windows. Steady background load never corrupted
	  the measurement; what corrupted an earlier run was a *change in
	  conditions between windows* of the same N (one window had roughly an
	  extra 35% of one core of GPU-using foreground activity, and in that
	  window the app's own CPU jumped from ~5.2% to 15.0% and its gpu-process
	  private bytes jumped 198.6 -> 274.0 MB) - so a window is now judged
	  against **this run's own baseline**, not an absolute number: it is
	  excluded when its external load departs from the run's median external
	  load by more than -ExternalLoadDeviationThresholdPercent points of one
	  core, or (an absolute safety net for a machine pinned end to end, e.g.
	  by a build, which a purely relative rule cannot see) its external load
	  exceeds -ExternalLoadAbsoluteCeilingPercent outright - see
	  [ExternalLoadAnalyzer]'s own doc comment for both constants' exact
	  justification and honest false-negative behavior. Because a relative
	  rule needs every window in the run before it can judge any one of them,
	  the exclusion decision is made once, at the end of the run
	  ([WidgetBudgetReport]::FinalizeExternalLoadExclusions), over windows
	  that were provisionally judged only against the absolute safety net as
	  they were captured (see `provisionalIsContaminated` vs `isContaminated`
	  in the JSON) - the incremental flush after each N still lands on disk
	  as the run progresses, it just reflects that provisional judgment until
	  the final flush recomputes it. An N with fewer than two clean windows
	  (after the final judgment) is reported as **not measured** - never
	  silently reported as 0 or a pass - alongside what was excluded and why.

	Needs a UI exe with an embedded frontend (`pnpm --dir ui tauri build
	--no-bundle`, or `cargo xtask build --release` - both produce
	`target/release/uplink-ui.exe` with `tauri/custom-protocol` on). A plain
	`cargo xtask build` also embeds the frontend now (item 7-6) but into
	`target/debug/uplink-ui.exe` - this script prefers `target/release` and
	only falls back to `target/debug` if no release exe exists (see -UiExe).
	Only a bare `cargo build -p uplink-ui` (no `tauri/custom-protocol`
	feature) still loads the Vite dev URL and is refused unless a dev server
	is listening - see [WidgetRunPreflight] - and a running agent. Each window also records a per-process breakdown
	([ProcessBreakdown] in PerfCommon.psm1) and the visible app windows. Unless
	-SkipAgent is passed, this script starts `target/dev-agent/uplink-agent.exe`
	itself (the same location `cargo xtask agent` runs from, so a
	developer's own foreground agent is never fought over the same exe path)
	against a freshly-stamped scratch data directory (deleted afterwards -
	never the same directory reused run to run, so a differently-versioned
	build never reopens another build's database - see [AgentStartupCheck]),
	and stops it afterwards - unless an agent process is already running, in
	which case it is left alone (assumed to be the developer's own). If the
	agent this script tried to start does not stay running, that failure is
	reported loudly (console and JSON), never silently treated as "no agent
	configured".

.PARAMETER Kind
	Widget type kind from ui/src/features/widgets/registry (full,
	compact-horizontal or compact-vertical).

.PARAMETER Mode
	Widget layering mode (window, always-on-top or on-desktop - the CLI
	spelling; written to widgets.json as WidgetMode's camelCase form).

.PARAMETER Counts
	Widget counts to measure. Default 0, 1, 2, 4 (0 is the required
	baseline the per-widget cost is measured against - every count must be
	0-16, this is a budget harness, not a stress test). Accepts either a real
	PowerShell array (`-Counts 0,1,2,4`, only from `-Command`/a PowerShell
	prompt - see the EXAMPLE below) or the single comma-separated string
	`-File` hands it (`-Counts 0,1,2,4` from an external shell); both are
	parsed the same way by [WidgetCountsParser]::Parse. Do not pass a bare
	comma list to `-File` expecting PowerShell's own array binding - that is
	exactly the bug this parser exists to catch instead of silently
	misreading as one number (see [WidgetCountsParser]'s own doc comment).

.PARAMETER WindowSeconds
	Length of each sampling window, once per N. Default 30 (shorter than
	Measure-UiPerf.ps1's default 60 because this script multiplies the
	window by every N in -Counts).

.PARAMETER Repeats
	Sampling windows per N (median + spread). Default 1, because each
	repeat re-launches the whole app; raise it for a less noisy number.

.PARAMETER UiExe
	Path to uplink-ui's executable. Defaults to target/release/uplink-ui.exe,
	falling back to target/debug/uplink-ui.exe.

.PARAMETER AgentExe
	Path to uplink-agent's executable, for the auto-started agent (see
	-SkipAgent). Defaults to target/dev-agent/uplink-agent.exe, falling back
	to target/debug then target/release.

.PARAMETER SkipAgent
	Do not start or stop an agent - use whatever is already running (or
	none, if the widget kind under test tolerates a disconnected feed).

.PARAMETER SettleSeconds
	Wait after launch/hide before sampling starts, so first-paint and
	WebView2 subprocess spin-up are excluded from the window. Default 8.

.PARAMETER AllowVisibleMainWindow
	Measure with the main window visible instead of aborting when it cannot
	be hidden to the tray. Off by default: without it, the script fails
	loudly (before launching anything, if the shell is elevated - see the
	.NOTES on why CDP cannot hide the window there; or mid-run, if
	close-to-tray fails for any other reason) rather than silently measuring
	a visible window and reporting numbers that do not match the hidden-tray
	state this harness is meant to measure.

.PARAMETER ExternalLoadDeviationThresholdPercent
	A sampling window is excluded from every median (both the per-renderer
	direct measurement and the tree-difference cross-check) when other
	processes' CPU - excluding this app's own tree and this script's own
	PowerShell process - departs from this run's own baseline (the median
	external load across every window in the run) by more than this many
	percentage points of one logical core (see [ExternalLoadAnalyzer]).
	Default 10.0: a live probe on a normal, busy developer desktop measured a
	steady 15-16% of one core of ordinary background load with only ~1 point
	of window-to-window jitter, while the contamination episode that
	motivated this check added roughly an extra 35 points on top of whatever
	the baseline was - so 10 points sits well above ordinary jitter and well
	below a genuine contamination episode, with margin either way. Honest
	limitation: if the whole run is uniformly busy from start to end, this
	relative check sees no outlier and reports the run as clean-looking even
	though it is degraded throughout - see -ExternalLoadAbsoluteCeilingPercent
	for the (partial) safety net against that case. Lower it if a machine's
	own window-to-window jitter is unusually high and clean windows keep
	getting flagged as dirty by accident; raise it only if it is rejecting
	windows that are demonstrably clean.

.PARAMETER ExternalLoadAbsoluteCeilingPercent
	Absolute safety net alongside -ExternalLoadDeviationThresholdPercent: a
	sampling window is also excluded outright when other processes' CPU
	exceeds this percent of one logical core, regardless of this run's own
	baseline - for the pathological case a purely relative rule cannot catch,
	where the whole machine is heavily loaded for the entire run (e.g. pinned
	by a build) and so has no internal outlier to flag. Default 50.0: more
	than 3x the steady 15-16% of one core a normal, busy developer desktop
	measured at rest (so it will not fire on ordinary background load), while
	still comfortably under what an actively-compiling core commonly shows
	(100%+ of one core). Also used, before any window has been sampled, to
	decide whether the pre-run warning below fires.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind full -Mode window

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind compact-horizontal -Mode always-on-top -Counts 0,1,4 -Repeats 3

.EXAMPLE
	powershell -ExecutionPolicy Bypass -Command "& 'scripts/perf/Measure-WidgetPerf.ps1' -Kind full -Mode window -Counts 0,1,2,4 -Repeats 3"

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-WidgetPerf.ps1 (item 6-17)

	Reuses Logger/ScriptControl/MachineState/UiProcessSampler from
	PerfCommon.psm1 (item 6-17, extracted from Measure-UiPerf.ps1's item 4-4
	implementation) rather than duplicating them - see that module's own doc
	comment for why it is a `.psm1` imported with `using module` and not a
	dot-sourced `.ps1`.

	"Hidden to tray" here means the main window is closed via WM_CLOSE with
	close-to-tray enabled - the same code path Settings -> tray drives
	(`ui/src-tauri/src/tray.rs`'s `register_window_close_guard`). This
	matters since item 7-1: WebView2's `SetIsVisible` fix (18-24% of one
	core saved while hidden) is only wired into the app's own hide/show
	paths - the tray menu, this close guard, single-instance, and the
	widget host - not a raw `ShowWindow(SW_HIDE)` on the window handle,
	which bypasses it entirely and would still measure the pre-fix cost.
	Close-to-tray's enabled/confirmed state is a frontend `localStorage`
	preference (`ui/src/app/store/uiStore.ts`) this script cannot set
	without driving the UI, so [WebViewDevTools] instead calls the same
	Tauri command the Settings toggle calls (`set_close_to_tray_enabled`)
	directly over WebView2's Chrome DevTools Protocol, then posts WM_CLOSE
	to the main window so the close guard itself decides to hide rather
	than exit. If the process exits instead (no tray icon on this machine,
	or the guard did not fire), the script fails loudly rather than
	silently measuring a window the fix never applied to.

	**Elevated shells cannot use CDP this way - confirmed as WebView2's own
	behavior, not a bug in this script.** The Chromium/WebView2 Runtime
	(observed from Runtime 150 onward) deliberately ignores user-scoped CDP
	overrides - including the WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
	environment variable this script sets - when the host process is
	elevated (High Integrity Level): only an HKLM policy or the WebView2 API
	itself are honored for an elevated host, as a hardening measure against
	a lower-privileged env var reconfiguring a higher-privileged browser
	process (see MicrosoftEdge/WebView2Feedback#5640 and #5718). So in an
	elevated shell, [WebViewDevTools]::FindMainWindowWebSocketUrl never finds
	a target - the port never opens - no matter how long the script waits;
	a real run's "could not reach the app's IPC bridge over CDP within 30s"
	failure in an elevated shell is this, not a slow race. Because this is a
	knowable-in-advance condition, the script now checks
	[WidgetRunPreflight]::IsElevated() before launching anything and aborts
	immediately with this explanation unless -AllowVisibleMainWindow is
	passed, instead of discovering it 30s into each of several measurement
	windows the way the bad run did. Any other close-to-tray failure (e.g.
	no tray icon on this machine) is still caught by the in-loop check and
	aborts the same way - see the main script body. Widget windows
	are unaffected either way: with the shipped default
	`keepOpenWhenMainClosed: true`, `ui/src-tauri/src/widgets/manager.rs`'s
	`main_hidden` is a no-op for widget visibility, and the per-widget
	number this script reports is a *difference* between two runs that both
	hide the main window the same way - the main window's own hidden-state
	cost is common to every N and cancels out.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("full", "compact-horizontal", "compact-vertical")]
	[string]$Kind = "full",

	[Parameter(Mandatory = $false)]
	[ValidateSet("window", "always-on-top", "on-desktop")]
	[string]$Mode = "window",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string[]]$Counts = @("0,1,2,4"),

	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 3600)]
	[int]$WindowSeconds = 30,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 1,

	[Parameter(Mandatory = $false)]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[string]$AgentExe,

	[Parameter(Mandatory = $false)]
	[switch]$SkipAgent,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 120)]
	[int]$SettleSeconds = 8,

	[Parameter(Mandatory = $false)]
	[switch]$AllowVisibleMainWindow,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0.1, 1000)]
	[double]$ExternalLoadDeviationThresholdPercent = 10.0,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0.1, 1000)]
	[double]$ExternalLoadAbsoluteCeilingPercent = 50.0
)

#region Classes

# Parses -Counts into a sorted, deduped, validated [int[]] - pure and
# argument-shape-agnostic, so it is unit-testable on its own (see
# scripts/perf/README.md's "Counts parsing" note) and handles both ways
# -Counts can arrive:
#   - `-Command "& '...' -Counts 0,1,2,4"` (or typed at a PowerShell prompt):
#     a real PowerShell array literal, bound to $Counts as several string
#     elements ("0","1","2","4").
#   - `-File Measure-WidgetPerf.ps1 -Counts 0,1,2,4` from an external shell:
#     commas are not argument separators on a command line, so this arrives
#     as one element, the literal string "0,1,2,4".
# The bug this fixes: with $Counts typed [int[]], PowerShell's own numeric
# coercion of that single "0,1,2,4" string read it as one thousands-grouped
# number (124), not a four-element array - which is how a real run silently
# opened 124 widget windows. Typing the parameter [string[]] instead (see
# the param block) avoids that misparse for both call shapes, and this class
# does the actual splitting/validation explicitly rather than leaving it to
# implicit numeric coercion.
class WidgetCountsParser {
	static [int]$MinCount = 0
	static [int]$MaxCount = 16

	# $raw is whatever PowerShell bound -Counts to: one or more strings, each
	# possibly itself comma-separated (the -File shape above). Every element
	# is re-split on comma before validation, so both shapes normalise to the
	# same flat token list.
	static [int[]] Parse([string[]]$raw) {
		$tokens = New-Object System.Collections.Generic.List[string]
		foreach ($item in @($raw)) {
			if ($null -eq $item) { continue }
			foreach ($piece in ($item -split ",")) {
				$trimmed = $piece.Trim()
				if ($trimmed.Length -gt 0) { $tokens.Add($trimmed) }
			}
		}
		if ($tokens.Count -eq 0) {
			throw "-Counts gave no widget counts to measure"
		}

		$parsed = New-Object System.Collections.Generic.List[int]
		foreach ($token in $tokens) {
			$value = 0
			$isInteger = [int]::TryParse(
				$token,
				[System.Globalization.NumberStyles]::None,
				[System.Globalization.CultureInfo]::InvariantCulture,
				[ref]$value)
			if (-not $isInteger) {
				throw "-Counts value '$token' is not a whole number - pass widget counts like 0,1,2,4"
			}
			if ($value -lt [WidgetCountsParser]::MinCount -or $value -gt [WidgetCountsParser]::MaxCount) {
				throw "-Counts value $value is out of range - widget counts must be $([WidgetCountsParser]::MinCount)-$([WidgetCountsParser]::MaxCount) (this is a budget harness, not a stress test)"
			}
			$parsed.Add($value)
		}

		$unique = @($parsed | Sort-Object -Unique)
		if ($unique -notcontains 0) {
			throw "-Counts must include 0 (the required baseline every per-widget delta is measured against) - got $($unique -join ',')"
		}
		return $unique
	}
}

# Default window sizes match each kind's `defaultSize` in
# ui/src/features/widgets/registry/**/index.ts - not readable from Rust or
# from widgets.json itself (kind/settings are opaque to the Rust config
# model; see config.rs's own doc comment), so mirrored here deliberately.
class WidgetKindSizes {
	static [hashtable]$Sizes = @{
		"full"               = @{ width = 720; height = 110 }
		"compact-horizontal" = @{ width = 320; height = 64 }
		"compact-vertical"   = @{ width = 140; height = 260 }
	}
}

# Decides what [FileBackup]::Restore() must do with one backed-up file,
# given whether the file existed before this run started (`$hadOriginal` -
# recorded once, by Backup(), at its own start) and whether a file happens to
# be sitting at the target path right now (`$pathExistsNow`). Pure decision,
# no I/O, so it is unit-testable without a real filesystem - see
# scripts/perf/tests/FileBackup.Tests.ps1. Three outcomes:
#   - "restore": a real original existed - copy the backup back over the
#     path, regardless of what is there now (even if this run's own write
#     never happened, e.g. it failed before writing, the backup is still the
#     correct thing to have in place).
#   - "remove": no original existed, but something is at the path now (this
#     run's own write) - delete it so the file goes back to not existing,
#     never left behind as an empty or default file.
#   - "noop": no original existed and nothing is there now - nothing to do.
class FileBackupPlan {
	static [string] RestoreAction([bool]$hadOriginal, [bool]$pathExistsNow) {
		if ($hadOriginal) { return "restore" }
		if ($pathExistsNow) { return "remove" }
		return "noop"
	}
}

# Backs up one file at its current path before this run overwrites it, and
# restores it afterwards - byte-identically on success and on failure alike
# (the caller's own try/finally calls Restore() unconditionally regardless of
# how the run ended), including the case the file did not exist before this
# run started (removed again on Restore(), never left behind as an empty or
# default file - see [FileBackupPlan]'s "remove" action).
#
# Originally hand-written only for widgets.json; generalised here (defect,
# 2026-09-20 investigation) so `<app config dir>/tray.json`
# (`ui/src-tauri/src/tray_settings.rs`) gets the identical guarantee through
# the same class, rather than a second hand-written copy of the same
# mechanics: this script's hide-to-tray step now persists a change to that
# file via `set_close_to_tray_enabled` (it used to be a webview-only
# `localStorage` preference this script's own change never touched), so
# every run was silently leaving the operator with close-to-tray enabled
# whether or not that was their own preference.
#
# Known sharp edge, inherited unchanged from the original widgets.json-only
# version and not fixed here (out of scope for this defect): Backup()
# captures whatever it finds at its own start, so a nested or concurrent run
# of this script backs up whatever an *outer*, still-running instance has
# already written, not the operator's true original - Restore() then puts
# back the outer run's in-progress state, not the operator's file.
# [InstancePrecondition] refuses to start a second run once uplink-ui itself
# is already up, which covers the common case, but not two script processes
# racing before either has launched uplink-ui.
class FileBackup {
	[string]$Path
	[string]$BackupPath
	[string]$Label
	[bool]$HadOriginal

	FileBackup([string]$path, [string]$label) {
		$this.Path = $path
		$this.BackupPath = "$path.perf-backup"
		$this.Label = $label
		$this.HadOriginal = $false
	}

	[void] Backup() {
		if (Test-Path $this.Path) {
			$this.HadOriginal = $true
			Copy-Item -Path $this.Path -Destination $this.BackupPath -Force
			[Logger]::Logger.Log("backed up existing $($this.Label) to $($this.BackupPath)", "DarkGray")
		}
		else {
			$this.HadOriginal = $false
		}
	}

	[void] Restore() {
		$action = [FileBackupPlan]::RestoreAction($this.HadOriginal, (Test-Path $this.Path))
		if ($action -eq "restore") {
			Copy-Item -Path $this.BackupPath -Destination $this.Path -Force
			[Logger]::Logger.Log("restored the original $($this.Label)", "DarkGray")
		}
		elseif ($action -eq "remove") {
			Remove-Item -Path $this.Path -Force -ErrorAction SilentlyContinue
			[Logger]::Logger.Log("removed the $($this.Label) this run created (none existed before)", "DarkGray")
		}
		if ((Test-Path $this.BackupPath)) {
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
		}
	}
}

# Writes N widgets.json entries of one kind/mode; backup/restore of the
# operator's real file is delegated to [FileBackup] (see its own doc
# comment). `WidgetConfig`/`WidgetsFile` shapes match
# ui/src-tauri/src/widgets/config.rs exactly (camelCase, x/y omitted so they
# default to `None` and the OS picks the first position).
class WidgetConfigWriter {
	[string]$Path
	[FileBackup]$FileBackup

	WidgetConfigWriter([string]$path) {
		$this.Path = $path
		$this.FileBackup = [FileBackup]::new($path, "widgets.json")
	}

	static [string] ModeJson([string]$mode) {
		if ($mode -eq "window") { return "window" }
		if ($mode -eq "always-on-top") { return "alwaysOnTop" }
		if ($mode -eq "on-desktop") { return "onDesktop" }
		throw "unknown widget mode '$mode'"
	}

	[void] Backup() {
		$this.FileBackup.Backup()
	}

	[void] Restore() {
		$this.FileBackup.Restore()
	}

	[void] WriteWidgets([string]$kind, [string]$mode, [int]$count) {
		$dir = Split-Path -Parent $this.Path
		New-Item -ItemType Directory -Force -Path $dir | Out-Null
		$size = [WidgetKindSizes]::Sizes[$kind]
		$modeJson = [WidgetConfigWriter]::ModeJson($mode)
		$widgets = @()
		for ($i = 0; $i -lt $count; $i++) {
			$widgets += [ordered]@{
				id       = "perf-$i"
				kind     = $kind
				mode     = $modeJson
				open     = $true
				geometry = [ordered]@{ width = $size.width; height = $size.height }
				settings = $null
			}
		}
		$file = [ordered]@{
			version                = 1
			keepOpenWhenMainClosed = $true
			widgets                = @($widgets)
		}
		$json = $file | ConvertTo-Json -Depth 8
		# No BOM: serde_json (config.rs's ConfigStore::load) does not skip a
		# leading byte-order mark, so a BOM'd file would be treated as
		# corrupt and moved aside to widgets.json.bad.
		[System.IO.File]::WriteAllText($this.Path, $json, (New-Object System.Text.UTF8Encoding($false)))
	}
}

# Decides whether this run must refuse to start at all because an
# uplink-ui/Arcane Uplink process is already running (diagnostic defect,
# 2026-09-19 investigation): [WidgetProcessController]::StopUi force-killed
# every such process on the machine regardless of who started it, and
# [UiProcessSampler]::Discover bound to the *oldest* one found globally - so
# a developer's own running app, a leftover from a previous run, or another
# agent's own launch was either killed out from under them or silently
# measured instead of this run's own process. Now StopUi only ever stops the
# one process this controller itself started (see its own doc comment), which
# makes an already-running instance merely *wrong* instead of *destructive* -
# but it is still not safe to proceed: the harness cannot produce a valid
# measurement while another instance is up anyway, since both would fight
# over the same WebView2 user-data directory
# (`<app config dir>/EBWebView`) uplink-ui uses. Pure decision over an
# already-fetched process list, so it is unit-testable without a live
# process - see scripts/perf/tests/InstancePrecondition.Tests.ps1.
class InstancePrecondition {
	# $existingProcesses: whatever `Get-Process -Name
	# ([UiProcessSampler]::HostNames)` already returned (live I/O stays in
	# the caller) - any objects exposing `.Id`. Never $false just because the
	# list is empty vs $null; both mean "nothing already running".
	static [psobject] Evaluate([array]$existingProcesses) {
		$existing = @($existingProcesses | Where-Object { $_ })
		if ($existing.Count -eq 0) {
			return [pscustomobject]@{ mustAbort = $false; message = $null }
		}
		$ids = ($existing | ForEach-Object { $_.Id }) -join ", "
		$message = "an uplink-ui / Arcane Uplink process is already running (PID(s): $ids) - close it first. " + `
			"This harness only ever stops the uplink-ui process it itself starts (never an unrelated one), and " + `
			"it cannot share uplink-ui's WebView2 user-data directory with another running instance anyway, so " + `
			"it refuses to start rather than produce an invalid measurement or contend with your own running app."
		return [pscustomobject]@{ mustAbort = $true; message = $message }
	}
}

# Decides whether one EnsureAgent start attempt actually stayed up, from
# already-captured facts (process exit state, exit code, the tail of
# uplink-agent-fatal.log if any) - pure, no I/O, so it is unit-testable
# without a live process; see scripts/perf/tests/AgentStartupCheck.Tests.ps1.
# Defect 3, 2026-09-20 investigation: EnsureAgent used to just sleep 3s and
# assume success - `target\dev-agent\uplink-agent.exe` failed to start
# against a stale scratch data dir with rusqlite_migration's own "migration
# number too high" (visible in uplink-agent-fatal.log), and the run silently
# proceeded with no agent at all, reporting numbers as if the agent route
# were simply unavailable by configuration rather than a failed start
# attempt. This codebase's rule: a silent fallback that changes what is being
# measured must be reported, never assumed - it is fine for the harness to
# continue on the in-process fallback route (a legitimate thing to measure,
# already reported via `expectedFeedRoute`), but the failed start itself must
# say so, loudly, with why.
class AgentStartupCheck {
	# $hasExited: whether the process EnsureAgent started is no longer
	# running a few seconds after launch (the same "did it stay up" signal
	# Measure-AgentPerf.ps1's own AgentHarness::Start already uses).
	# $exitCode may be $null when it could not be read. $fatalLogTail is
	# whatever uplink-agent-fatal.log's last line said (see
	# crates/uplink-agent/src/main.rs's write_fatal_log), or $null when that
	# file has no entry - a crash that never reached fatal-log logging (e.g.
	# killed by the OS) honestly has no tail to report.
	static [psobject] Evaluate([bool]$hasExited, [System.Nullable[int]]$exitCode, [string]$fatalLogTail) {
		if (-not $hasExited) {
			return [pscustomobject]@{ started = $true; reason = $null }
		}
		$codeText = if ($null -ne $exitCode) { "exit code $exitCode" } else { "an unknown exit code" }
		$reason = if ($fatalLogTail) {
			"it exited immediately after launch ($codeText) - $fatalLogTail"
		}
		else {
			"it exited immediately after launch ($codeText) - no uplink-agent-fatal.log entry was found to explain why"
		}
		return [pscustomobject]@{ started = $false; reason = $reason }
	}
}

# Starts/stops the UI process tree and (unless -SkipAgent) a scratch agent,
# so every N in -Counts measures a fresh, cold process tree.
class WidgetProcessController {
	[string]$UiExe
	[string]$AgentExe
	[bool]$SkipAgent
	[bool]$StartedAgent
	[System.Diagnostics.Process]$AgentProcess
	[string]$AgentDataDir
	[string]$AgentLogDir
	# Set by EnsureAgent when the scratch agent it tried to start did not
	# stay running (see [AgentStartupCheck]) - kept distinct from
	# `StartedAgent` staying $false, which also (and ambiguously) covers
	# -SkipAgent and "one was already running": this codebase's rule is that
	# a start failure must always be reported, never left indistinguishable
	# from a deliberate choice not to start one at all.
	[bool]$AgentStartFailed
	[string]$AgentStartFailureReason
	# The uplink-ui process this controller itself started and currently
	# considers "ours to stop" - $null whenever none is running under this
	# controller's management (before the first StartUi, or after StopUi has
	# run). Never any other uplink-ui process on the machine - see StopUi's
	# own doc comment and [InstancePrecondition] for why that distinction is
	# the actual fix, not merely a refactor.
	[System.Diagnostics.Process]$UiProcess

	WidgetProcessController([string]$uiExe, [string]$agentExe, [bool]$skipAgent, [string]$agentDataDir) {
		$this.UiExe = $uiExe
		$this.AgentExe = $agentExe
		$this.SkipAgent = $skipAgent
		$this.AgentDataDir = $agentDataDir
		$this.AgentLogDir = Join-Path $agentDataDir "logs"
		$this.StartedAgent = $false
		$this.AgentStartFailed = $false
	}

	[void] EnsureAgent() {
		if ($this.SkipAgent) { return }
		$existing = Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue
		if ($existing) {
			[Logger]::Logger.Log("an uplink-agent is already running (PID $($existing[0].Id)) - leaving it alone", "DarkGray")
			return
		}
		# A freshly-stamped scratch data dir every run - never a fixed,
		# reused path (defect 3, 2026-09-20 investigation): a
		# differently-versioned uplink-agent build (fewer migrations than
		# whatever build last opened this exact dir) refuses to open a
		# database whose user_version a newer/dev build already advanced past
		# what it knows how to migrate (rusqlite_migration's own "migration
		# number too high"). Mirrors Measure-AgentPerf.ps1's own AgentHarness,
		# which already stamps its data dir per run for the same reason.
		# CleanupAgentData() removes it again once this run is done.
		New-Item -ItemType Directory -Force -Path $this.AgentDataDir | Out-Null
		New-Item -ItemType Directory -Force -Path $this.AgentLogDir | Out-Null
		[Logger]::Logger.Log("starting scratch agent: $($this.AgentExe) console --data-dir $($this.AgentDataDir) --log-dir $($this.AgentLogDir)", "DarkGray")
		$this.AgentProcess = Start-Process -FilePath $this.AgentExe `
			-ArgumentList @("console", "--data-dir", $this.AgentDataDir, "--log-dir", $this.AgentLogDir) `
			-WindowStyle Hidden -PassThru
		$this.StartedAgent = $true
		Start-Sleep -Seconds 3
		$this.AgentProcess.Refresh()
		$hasExited = $this.AgentProcess.HasExited
		$exitCode = $null
		if ($hasExited) {
			try { $exitCode = $this.AgentProcess.ExitCode } catch { $exitCode = $null }
		}
		$fatalTail = [WidgetProcessController]::ReadFatalLogTail($this.AgentLogDir)
		$check = [AgentStartupCheck]::Evaluate($hasExited, $exitCode, $fatalTail)
		if (-not $check.started) {
			$this.StartedAgent = $false
			$this.AgentStartFailed = $true
			$this.AgentStartFailureReason = $check.reason
			[Logger]::Logger.LogDisplay(
				"WARNING: the scratch agent this harness tried to start did not stay running - $($check.reason). Continuing without an agent: the widget feed will run the in-process fallback route instead of the agent route this run intended to measure - reported here and as agentStartFailed/agentStartFailureReason in the JSON, never assumed silently.",
				"Red")
		}
	}

	# Last line of uplink-agent-fatal.log in $logDir
	# (crates/uplink-agent/src/main.rs's write_fatal_log), or $null when the
	# file does not exist or is empty.
	static [string] ReadFatalLogTail([string]$logDir) {
		try {
			$path = Join-Path $logDir "uplink-agent-fatal.log"
			if (-not (Test-Path $path)) { return $null }
			$lastLine = Get-Content -Path $path -Tail 1 -ErrorAction Stop
			if (-not $lastLine) { return $null }
			return $lastLine
		}
		catch {
			return $null
		}
	}

	[void] StopAgent() {
		if (-not $this.StartedAgent -or -not $this.AgentProcess) { return }
		Stop-Process -Id $this.AgentProcess.Id -Force -ErrorAction SilentlyContinue
		$this.AgentProcess.WaitForExit(5000) | Out-Null
	}

	# Deletes the scratch agent data dir this run's own EnsureAgent created
	# (see its own doc comment on why it is freshly stamped, never reused).
	# Test-Path makes this a no-op when EnsureAgent never created it
	# (-SkipAgent, or an already-running agent was left alone).
	[void] CleanupAgentData() {
		if (Test-Path $this.AgentDataDir) {
			Remove-Item -Path $this.AgentDataDir -Recurse -Force -ErrorAction SilentlyContinue
		}
	}

	# Stops only $this.UiProcess (the one uplink-ui process this controller
	# itself started) and that process's own WebView2 descendants, rooted at
	# its PID via [UiProcessSampler]::DescendantWebViewProcessIds - never
	# every uplink-ui/Arcane Uplink process on the machine by name, which is
	# what force-killed an unrelated running instance before this fix (see
	# the module doc's "Two methodology defects" note is about the marginal
	# math; this one - a diagnostic defect, not a methodology one - was found
	# by a 2026-09-19 investigation into a run that was initially suspected
	# of being a product crash and was not). Safe to call when nothing is
	# tracked (e.g. before the first StartUi, or if StopUi already ran) -
	# a no-op in that case.
	[void] StopUi() {
		if (-not $this.UiProcess) { return }
		$rootId = $this.UiProcess.Id
		$webviewIds = [UiProcessSampler]::DescendantWebViewProcessIds($rootId)
		Stop-Process -Id $rootId -Force -ErrorAction SilentlyContinue
		foreach ($id in $webviewIds) {
			Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
		}
		if ($webviewIds.Count -gt 0 -or (Get-Process -Id $rootId -ErrorAction SilentlyContinue)) {
			Start-Sleep -Seconds 2
		}
		$this.UiProcess = $null
	}

	# Returns the launched Process (from `-PassThru`) so the caller can bind
	# [UiProcessSampler] to this exact PID instead of discovering by name -
	# see [UiProcessSampler]::BindToProcess's own doc comment. Also tracked
	# on $this.UiProcess so StopUi knows what it owns.
	[System.Diagnostics.Process] StartUi() {
		# Read by WebView2 on process start (Start-Process's child inherits
		# the calling process's environment block) - opens the CDP port
		# [WebViewDevTools] uses to enable close-to-tray on the main window
		# before it is closed to the tray.
		$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = [WebViewDevTools]::BrowserArguments()
		$this.UiProcess = Start-Process -FilePath $this.UiExe -PassThru
		return $this.UiProcess
	}
}

# Whole-machine cumulative CPU-seconds per process, for [ExternalLoadAnalyzer]
# to diff around a sampling window - deliberately every process, not just the
# top few (unlike [MachineState]::TopProcesses), so a start/end diff attempts
# to catch anything, not just whatever happened to be in the top 5 at one
# instant. Thin I/O wrapper; the testable logic is [ExternalLoadAnalyzer]'s
# own Diff/Evaluate, which take plain hashtables so synthetic data needs no
# live process tree.
class ExternalProcessSampler {
	# pid -> @{ name; cpuSeconds } for every process visible to this user at
	# the moment of capture.
	static [hashtable] CaptureAll() {
		$snapshot = @{}
		try {
			foreach ($p in (Get-Process -ErrorAction SilentlyContinue)) {
				$snapshot[[int]$p.Id] = @{ name = $p.ProcessName; cpuSeconds = $p.CPU }
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
		return $snapshot
	}
}

# Detects a sampling window contaminated by unrelated system load (defect 2,
# 2026-09-20 analysis, reworked 2026-09-19 follow-up investigation): a run's
# `full` N=4 windows swung from ~5.2% to 15.0% app CPU and 198.6 -> 274.0 MB
# gpu-process private bytes exactly when `brave` (10-12% of one core) and
# `claude` (19-23%) were also active, and the median-of-3 silently picked the
# contaminated window. The first version of this fix flagged a window whenever
# its external load exceeded a fixed absolute percentage - wrong, because a
# normal developer desktop's ordinary background apps (a tray widget engine,
# a chat client, a game launcher, an editor, all merely idling) were found by
# a live probe to sum to a *steady* 15-16% of one core continuously, which
# flagged every window on that machine and made the harness unusable there.
# What actually invalidates a window is not steady load, it is a *change in
# conditions relative to the run's own other windows* - so the rule here
# targets variance against this run's own baseline, with an absolute ceiling
# kept only as a safety net for a uniformly pathological machine (see each
# constant's own comment for the exact numbers and their honest
# false-negative behavior). Pure functions of two [ExternalProcessSampler]
# snapshots (or synthetic equivalents) plus the window's wall-clock length -
# and, for Baseline/Judge, of plain percentages a caller has already computed
# - so this is unit-testable without a live process tree, see
# scripts/perf/README.md's "Contaminated windows" note.
class ExternalLoadAnalyzer {
	# Percentage points of one logical core a window's external load may
	# exceed this run's own baseline (the median external load across every
	# window in the run - see Baseline) by, before it is judged contaminated.
	# Default 10.0: a live probe on a normal, busy developer desktop measured
	# a steady 15-16% of one core of background load with only ~1 point of
	# window-to-window jitter (16.52% vs 15.56%, ~30s apart), while the
	# contamination episode above added roughly an extra 35 points on top of
	# whatever the baseline was - 10 points sits well above the observed
	# jitter and well below the observed excursion, with margin either way.
	# Honest limitation: if the whole run is uniformly busy from start to
	# end, no window departs from the run's own baseline, so this check alone
	# reports the run as clean-looking even though it is degraded throughout.
	static [double]$DefaultDeviationThresholdPercent = 10.0

	# Absolute safety net alongside DeviationThresholdPercent: a window is
	# also contaminated when its external load exceeds this percent of one
	# logical core outright, regardless of the run's own baseline - for the
	# pathological case the relative check above cannot see (the whole run
	# pinned by, say, a build, so every window looks alike and there is no
	# internal outlier). Default 50.0: more than 3x the steady 15-16% of one
	# core the live probe above measured at rest (so it will not fire on a
	# normal desktop's idle hum), while still comfortably under what an
	# actively-compiling core commonly shows (100%+ of one core).
	static [double]$DefaultAbsoluteCeilingPercent = 50.0

	# CPU-seconds burned during the window by every process in `$end` except
	# `$excludePids` (this app's own tree, discovered from the same window's
	# [ProcessBreakdown] snapshots, plus this script's own PowerShell
	# process). A process born mid-window (absent from `$start`) is charged
	# its full end-of-window CPU-seconds, the same "delta from zero"
	# convention [ProcessBreakdown]::Diff uses for the app's own processes. A
	# process that exited mid-window is invisible to `$end` and so cannot be
	# counted - a known, accepted gap (its CPU usage before exiting was real,
	# but there is no post-exit snapshot to diff against).
	static [array] Diff([hashtable]$start, [hashtable]$end, [int[]]$excludePids) {
		$rows = @()
		foreach ($processId in $end.Keys) {
			if ($excludePids -contains $processId) { continue }
			$e = $end[$processId]
			$startCpu = if ($start.ContainsKey($processId)) { $start[$processId].cpuSeconds } else { 0.0 }
			$cpuSeconds = $e.cpuSeconds - $startCpu
			if ($cpuSeconds -le 0) { continue }
			$rows += [pscustomobject]@{
				pid        = $processId
				name       = $e.name
				cpuSeconds = [math]::Round($cpuSeconds, 3)
			}
		}
		return @($rows | Sort-Object cpuSeconds -Descending)
	}

	# Raw measurement only - deliberately no exclusion decision here, because
	# that decision needs every window in the run to know the run's own
	# baseline (see Baseline/Judge below), not just this one window. Total
	# external load for one window, as percent of one logical core - the same
	# unit the app's own cpuPercentOfOneCore uses, so the two are directly
	# comparable when judging whether an app-CPU spike in this window is real
	# or is contamination - plus `offendingProcesses` (top 5 by CPU), which
	# gets logged so the operator sees why, by name.
	static [psobject] Evaluate([array]$diffRows, [double]$wallSeconds) {
		$total = 0.0
		foreach ($row in $diffRows) { $total += $row.cpuSeconds }
		$percent = if ($wallSeconds -gt 0) { [math]::Round(($total / $wallSeconds) * 100, 2) } else { 0.0 }
		$offenders = @($diffRows | Select-Object -First 5 | ForEach-Object {
				[pscustomobject]@{
					name                = $_.name
					pid                 = $_.pid
					cpuPercentOfOneCore = if ($wallSeconds -gt 0) { [math]::Round(($_.cpuSeconds / $wallSeconds) * 100, 2) } else { 0.0 }
				}
			})
		return [pscustomobject]@{
			externalCpuPercentOfOneCore = $percent
			offendingProcesses          = $offenders
		}
	}

	# This run's own baseline external load: the median of every window's
	# `externalCpuPercentOfOneCore` in the run (median, not mean, so a
	# handful of high windows do not drag the baseline itself upward the way
	# a mean would). Empty input returns 0.0 - Judge then falls back entirely
	# on the absolute ceiling, which is the correct behavior when there is no
	# baseline data to compare against.
	static [double] Baseline([double[]]$percents) {
		if ($percents.Count -eq 0) { return 0.0 }
		$sorted = $percents | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	# The actual exclusion decision: contaminated when this window's external
	# load departs from `$baselinePercent` by more than
	# `$deviationThresholdPercent` points of one core, or when it exceeds
	# `$absoluteCeilingPercent` outright regardless of baseline (see the
	# class's two Default* constants for the numbers and their justification).
	# `deviationFromBaselinePercent` is always returned, even when not
	# contaminated, so a saved result can be re-judged later from the JSON
	# alone without re-measuring anything live.
	static [psobject] Judge([double]$percent, [double]$baselinePercent, [double]$deviationThresholdPercent, [double]$absoluteCeilingPercent) {
		$deviation = [math]::Round($percent - $baselinePercent, 2)
		$isContaminated = ($deviation -gt $deviationThresholdPercent) -or ($percent -gt $absoluteCeilingPercent)
		return [pscustomobject]@{
			isContaminated               = $isContaminated
			deviationFromBaselinePercent = $deviation
		}
	}
}

# Direct per-widget cost measurement (defect 1, 2026-09-20 analysis),
# replacing the noise-dominated tree-difference marginal as the budgeted
# number: WebView2 gives every open window (the hidden main window, plus each
# open widget) its own renderer process, so a clean window's renderer count
# is exactly N+1, and each renderer's own private bytes/CPU is directly
# attributable to the window that owns it - no shared-process division, no
# noise from gpu-process/browser/utility movement. Pure functions of one
# window's `processes` breakdown ([ProcessBreakdown]::Diff's output), so this
# is unit-testable with synthetic process rows - no live process tree needed.
class RendererCostAnalyzer {
	# Renderer-role rows from one window's process breakdown.
	static [array] RendererRows([array]$processes) {
		if (-not $processes) { return @() }
		return @($processes | Where-Object { $_.role -eq "renderer" })
	}

	# The N+1 renderer-count assumption is load-bearing (see the script's own
	# module doc): a silent change in WebView2's process-per-window model
	# must never pass unnoticed, so a mismatch logs loudly and this window's
	# renderer readings are excluded from every median rather than
	# misattributed. Returns $true only when the count matches exactly.
	static [bool] AssertExpectedRendererCount([array]$rendererRows, [int]$count, [int]$windowIndex) {
		$expected = $count + 1
		$actual = $rendererRows.Count
		if ($actual -eq $expected) { return $true }
		$message = ("N={0} window {1}: expected {2} renderer process(es) (N+1: hidden main window plus {3} widget(s)) but found {4} - " + `
				"WebView2's process-per-window model may have changed; this window's per-renderer readings are excluded rather than misattributed") `
			-f $count, $windowIndex, $expected, $count, $actual
		[Logger]::Logger.Log($message, "Red")
		return $false
	}

	# One reading per renderer process, tagged with the N it came from so a
	# figure pooled across every N can still be broken down by N afterwards.
	static [array] PerRendererReadings([array]$rendererRows, [int]$count) {
		return @($rendererRows | ForEach-Object {
				[pscustomobject]@{
					count               = $count
					pid                 = $_.pid
					privateMb           = $_.privateMb
					cpuPercentOfOneCore = $_.cpuPercentOfOneCore
				}
			})
	}

	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	# Median and min-max spread of one numeric property (`privateMb` or
	# `cpuPercentOfOneCore`) across a list of per-renderer readings - used
	# both per-N and pooled across every N. `count` is 0 (median/min/max
	# $null, never 0) when there is nothing to summarize - an empty pool must
	# never read as a passing figure.
	static [psobject] Summarize([array]$readings, [string]$property) {
		$values = @($readings | ForEach-Object { $_.$property } | Where-Object { $null -ne $_ } | Sort-Object)
		if ($values.Count -eq 0) {
			return [pscustomobject]@{ median = $null; min = $null; max = $null; count = 0 }
		}
		return [pscustomobject]@{
			median = [RendererCostAnalyzer]::Median([double[]]$values)
			min    = $values[0]
			max    = $values[$values.Count - 1]
			count  = $values.Count
		}
	}
}

# One (cpu%, privateMb, rssMb) reading for one N, plus the N=0 baseline it was
# measured against - kept together so the delta-per-widget math has both
# numbers at hand without re-deriving which entry is the baseline. privateMb
# (sum of every process's own private bytes, from ProcessBreakdown.Diff) is
# the pass/fail metric; rssMb (total working-set RSS) is carried alongside as
# information only - see PrintAndBudgetCheck.
class WidgetBudgetReport {
	[string]$RepoRoot
	[hashtable]$Machine
	[string]$Kind
	[string]$Mode
	[double]$ExternalLoadDeviationThresholdPercent
	[double]$ExternalLoadAbsoluteCeilingPercent
	[System.Collections.Generic.List[psobject]]$PerCount
	# Set once, on first Save(), so every subsequent incremental flush
	# overwrites the same file instead of scattering one per AddCount call -
	# see Save()'s own doc comment.
	[string]$SavedPath
	# Flipped to $true by the caller only once the whole run finishes
	# successfully - Save() records this as `partial` in the JSON so a run
	# that failed mid-way is visibly incomplete rather than looking like a
	# normal, finished result.
	[bool]$Complete
	# Flipped to $true by FinalizeExternalLoadExclusions once every window's
	# contamination flag has been re-judged against the run's own baseline -
	# Save() records this in the JSON so a reader can tell whether `PerCount`
	# (and each window's `isContaminated`) reflects the run's final,
	# baseline-relative decision or only the provisional, absolute-ceiling-
	# only decision made as each window was captured (see
	# FinalizeExternalLoadExclusions's own doc comment).
	[bool]$ExternalLoadFinalized

	WidgetBudgetReport([string]$repoRoot, [hashtable]$machine, [string]$kind, [string]$mode, [double]$externalLoadDeviationThresholdPercent, [double]$externalLoadAbsoluteCeilingPercent) {
		$this.RepoRoot = $repoRoot
		$this.Machine = $machine
		$this.Kind = $kind
		$this.Mode = $mode
		$this.ExternalLoadDeviationThresholdPercent = $externalLoadDeviationThresholdPercent
		$this.ExternalLoadAbsoluteCeilingPercent = $externalLoadAbsoluteCeilingPercent
		$this.PerCount = New-Object System.Collections.Generic.List[psobject]
		$this.Complete = $false
		$this.ExternalLoadFinalized = $false
	}

	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	# Sum of privateMb across one sampling window's process breakdown (host
	# plus every WebView2 process) - the window's total private-bytes
	# footprint at the end of that window. A pure function of one $result's
	# `.processes` array, so it is testable without a live process tree.
	# Returns $null (never 0) when no process carries a privateMb value -
	# older result JSON predating that field, or an empty breakdown - because
	# an unknown private-bytes figure must never read as a passing 0 MB.
	static [System.Nullable[double]] TotalPrivateMb([array]$processes) {
		if (-not $processes) { return $null }
		$values = @($processes | ForEach-Object { $_.privateMb } | Where-Object { $null -ne $_ })
		if ($values.Count -eq 0) { return $null }
		return ($values | Measure-Object -Sum).Sum
	}

	# Defect 2 (2026-09-20 analysis, reworked 2026-09-19 follow-up): a window
	# whose `externalLoad.isContaminated` flag is set (see
	# [ExternalLoadAnalyzer]) had unrelated system load during it - real
	# contamination of the app's own CPU/private-bytes numbers, not just of
	# the tree-difference marginal - so it is dropped from every median
	# computed here, not only the old division. `isContaminated` reflects
	# whichever judgment has run on this result so far: the provisional,
	# absolute-ceiling-only decision made as the window was captured (before
	# this run's own baseline was known), or - once
	# FinalizeExternalLoadExclusions has run - the final, baseline-relative
	# decision. AddCount itself is called both times, over the same
	# `$results` objects, so this method does not need to know which; it
	# always reflects the current flag (see the script's own call sites and
	# module doc for when each judgment applies). With fewer than 2 clean
	# windows left, this N is recorded as **not measured**: `measured =
	# $false` and every median `$null` - never a number, never a pass, per
	# this codebase's "unknown is never 0" rule - and the caller is told what
	# was excluded and why.
	[void] AddCount([int]$count, [System.Collections.Generic.List[psobject]]$results) {
		$dirty = @($results | Where-Object { $_.externalLoad -and $_.externalLoad.isContaminated })
		foreach ($d in $dirty) {
			$offenders = ($d.externalLoad.offendingProcesses | ForEach-Object { "$($_.name) ($($_.cpuPercentOfOneCore)%)" }) -join ", "
			$reason = if ($null -ne $d.externalLoad.deviationFromBaselinePercent) {
				"$($d.externalLoad.externalCpuPercentOfOneCore)% external CPU of one core, $($d.externalLoad.deviationFromBaselinePercent) point(s) above this run's $($d.externalLoad.baselineExternalCpuPercentOfOneCore)% baseline (> $($this.ExternalLoadDeviationThresholdPercent)pt deviation threshold, or > $($this.ExternalLoadAbsoluteCeilingPercent)% absolute ceiling)"
			}
			else {
				"$($d.externalLoad.externalCpuPercentOfOneCore)% external CPU of one core (provisional - above the $($this.ExternalLoadAbsoluteCeilingPercent)% absolute ceiling; this run's own baseline is not known until every N has been sampled)"
			}
			[Logger]::Logger.Log(
				"N=${count}: excluding a contaminated window ($reason) - offending process(es): $offenders",
				"Yellow")
		}
		$clean = @($results | Where-Object { -not ($_.externalLoad -and $_.externalLoad.isContaminated) })

		if ($clean.Count -lt 2) {
			[Logger]::Logger.Log(
				"N=${count}: NOT MEASURED - only $($clean.Count) clean window(s) of $($results.Count) remain after excluding $($dirty.Count) contaminated window(s) (need >=2 for a median). Reported as unknown, not a pass - re-run this N, ideally with less background load",
				"Red")
			$this.PerCount.Add([pscustomobject]@{
					count            = $count
					measured         = $false
					cpuMedian        = $null
					privateMedian    = $null
					rssMedian        = $null
					rendererStats    = $null
					cleanWindowCount = $clean.Count
					dirtyWindowCount = $dirty.Count
					results          = $results
				})
			return
		}

		$cpu = [WidgetBudgetReport]::Median([double[]]($clean | ForEach-Object { $_.cpuPercentOfOneCore }))
		# Not a plain [double[]] cast: $null (unknown private bytes) silently
		# converts to 0 under that cast, which is exactly the "unknown reads
		# as a pass" bug this guards against - so unknown windows are dropped
		# before Median runs, and $private stays $null when none remain.
		$privateValues = @($clean | ForEach-Object { [WidgetBudgetReport]::TotalPrivateMb($_.processes) } | Where-Object { $null -ne $_ })
		$private = if ($privateValues.Count -gt 0) { [WidgetBudgetReport]::Median([double[]]$privateValues) } else { $null }
		$rss = [WidgetBudgetReport]::Median([double[]]($clean | ForEach-Object { $_.peakTotalRssMb }))

		# Direct per-renderer readings (defect 1) - only from clean windows
		# whose renderer count was verified as N+1 (a mismatched window's
		# readings were already logged loudly and excluded when captured -
		# see [RendererCostAnalyzer]::AssertExpectedRendererCount).
		$rendererReadings = @($clean | Where-Object { $_.rendererCountOk } | ForEach-Object { $_.rendererReadings } | Where-Object { $_ })
		$rendererStats = [pscustomobject]@{
			private  = [RendererCostAnalyzer]::Summarize($rendererReadings, "privateMb")
			cpu      = [RendererCostAnalyzer]::Summarize($rendererReadings, "cpuPercentOfOneCore")
			readings = $rendererReadings
		}

		$this.PerCount.Add([pscustomobject]@{
				count            = $count
				measured         = $true
				cpuMedian        = $cpu
				privateMedian    = $private
				rssMedian        = $rss
				rendererStats    = $rendererStats
				cleanWindowCount = $clean.Count
				dirtyWindowCount = $dirty.Count
				results          = $results
			})
	}

	# Re-judges every captured window's contamination flag against this run's
	# own baseline, once every N has been sampled and every window's raw
	# external load is known - a relative rule cannot judge any one window
	# before it has seen them all. Each window's `externalLoad.isContaminated`
	# was set provisionally as it was captured (absolute-ceiling-only, since
	# the run's baseline did not exist yet - see [ExternalLoadAnalyzer]'s own
	# doc comment); that provisional value is preserved in
	# `provisionalIsContaminated` (untouched from here on) so the JSON always
	# says which judgment is which, rather than leaving a stale field once
	# `isContaminated` is overwritten with the final decision below. After
	# updating every window, every count's summary (medians, measured/not
	# measured, renderer stats) is rebuilt from scratch via AddCount, since
	# those were previously computed from the provisional flags.
	[void] FinalizeExternalLoadExclusions() {
		$countsAndResults = @($this.PerCount | ForEach-Object { [pscustomobject]@{ count = $_.count; results = $_.results } })
		$allResults = @($countsAndResults | ForEach-Object { $_.results } | Where-Object { $_ -and $_.externalLoad })

		$percents = @($allResults | ForEach-Object { $_.externalLoad.externalCpuPercentOfOneCore })
		$externalBaselinePercent = [ExternalLoadAnalyzer]::Baseline([double[]]$percents)

		foreach ($result in $allResults) {
			$judged = [ExternalLoadAnalyzer]::Judge(
				$result.externalLoad.externalCpuPercentOfOneCore,
				$externalBaselinePercent,
				$this.ExternalLoadDeviationThresholdPercent,
				$this.ExternalLoadAbsoluteCeilingPercent)
			# provisionalIsContaminated already holds whatever isContaminated
			# was at capture time - set once, in the script's sampling loop,
			# and never touched again, so it stays the honest record of the
			# in-run decision even after isContaminated below is overwritten.
			$result.externalLoad.baselineExternalCpuPercentOfOneCore = $externalBaselinePercent
			$result.externalLoad.deviationFromBaselinePercent = $judged.deviationFromBaselinePercent
			$result.externalLoad.isContaminated = $judged.isContaminated
		}

		$this.PerCount.Clear()
		foreach ($cr in $countsAndResults) {
			$this.AddCount($cr.count, $cr.results)
		}
		$this.ExternalLoadFinalized = $true
	}

	# Pools every verified renderer reading across every measured N into one
	# figure - the primary per-widget number this harness checks against the
	# budget (see the script's module doc for the caveat that this excludes a
	# window's share of the shared browser/GPU/utility processes).
	[psobject] PooledRendererStats() {
		$readings = @($this.PerCount | Where-Object { $_.rendererStats } | ForEach-Object { $_.rendererStats.readings } | Where-Object { $_ })
		return [pscustomobject]@{
			private  = [RendererCostAnalyzer]::Summarize($readings, "privateMb")
			cpu      = [RendererCostAnalyzer]::Summarize($readings, "cpuPercentOfOneCore")
			readings = $readings
		}
	}

	[psobject] Baseline() {
		return $this.PerCount | Where-Object { $_.count -eq 0 -and $_.measured -ne $false } | Select-Object -First 1
	}

	# The marginal (steady, per-added-widget) cost between each pair of
	# consecutive *measured* counts, sorted ascending from the N=0 baseline -
	# not the old (total(N)-total(0))/N division, which conflates the
	# one-time shared-feed startup cost with the first widget's own cost
	# (user decision, 2026-09-19: the feed is a one-time cost, reported
	# separately, not charged to the first widget). A pure function of the
	# `$perCount` list `AddCount` builds, so it is testable without a live
	# process tree. Returns `@()` if there is no N=0 baseline.
	#
	# Each entry: count, prevCount, addedWidgets (count - prevCount),
	# isSteady (prevCount -gt 0 - $false only for the first non-zero N, whose
	# delta from the baseline still carries the feed startup and so is never
	# budget-checked directly), cpuMarginal/rssMarginal/privateMarginal (all
	# per added widget; privateMarginal is $null, never 0, when private
	# bytes is unknown on either side).
	static [array] MarginalEntries([array]$perCount) {
		$measured = @($perCount | Where-Object { $_.measured -ne $false })
		$baseline = @($measured | Where-Object { $_.count -eq 0 }) | Select-Object -First 1
		if (-not $baseline) { return @() }
		$sorted = @($measured | Where-Object { $_.count -gt 0 } | Sort-Object count)
		$entries = @()
		$prev = $baseline
		foreach ($entry in $sorted) {
			$addedWidgets = $entry.count - $prev.count
			$privateMarginal = $null
			if ($null -ne $entry.privateMedian -and $null -ne $prev.privateMedian) {
				$privateMarginal = [math]::Round(($entry.privateMedian - $prev.privateMedian) / $addedWidgets, 1)
			}
			$entries += [pscustomobject]@{
				count           = $entry.count
				prevCount       = $prev.count
				addedWidgets    = $addedWidgets
				isSteady        = ($prev.count -gt 0)
				cpuMarginal     = [math]::Round(($entry.cpuMedian - $prev.cpuMedian) / $addedWidgets, 3)
				rssMarginal     = [math]::Round(($entry.rssMedian - $prev.rssMedian) / $addedWidgets, 1)
				privateMarginal = $privateMarginal
			}
			$prev = $entry
		}
		return $entries
	}

	[void] PrintAndBudgetCheck() {
		$baseline = $this.Baseline()
		[Logger]::Logger.LogDisplay("Results - kind=$($this.Kind) mode=$($this.Mode)", "Cyan")

		foreach ($entry in ($this.PerCount | Where-Object { $_.measured -eq $false } | Sort-Object count)) {
			[Logger]::Logger.Log(
				"N=$($entry.count): NOT MEASURED - $($entry.cleanWindowCount) clean window(s) of $($entry.cleanWindowCount + $entry.dirtyWindowCount) after excluding $($entry.dirtyWindowCount) contaminated window(s)",
				"Red")
		}

		if (-not $baseline) {
			[Logger]::Logger.Log("no N=0 baseline was measured (or it was excluded as not-measured) - cannot compute a per-widget delta", "Yellow")
			return
		}
		$baselinePrivateText = if ($null -eq $baseline.privateMedian) { "unknown (no private-bytes data)" } else { "$($baseline.privateMedian) MB" }
		[Logger]::Logger.Log(
			"N=0 baseline: $($baseline.cpuMedian)% of one core, $baselinePrivateText private bytes, $($baseline.rssMedian) MB working set (info)",
			"DarkGray")

		# --- Primary metric: direct per-renderer measurement (defect 1) ---
		[Logger]::Logger.LogDisplay("Per-renderer direct measurement (PRIMARY per-widget metric)", "Cyan")
		[Logger]::Logger.Log(
			"Caveat: a renderer's private bytes/CPU exclude its window's share of the shared browser/gpu-process/utility processes - this is the per-widget MARGINAL cost of one more widget (exactly what the <=80MB, <=1% budget means), not the whole app's cost.",
			"DarkGray")
		foreach ($entry in ($this.PerCount | Where-Object { $_.measured -ne $false } | Sort-Object count)) {
			$rs = $entry.rendererStats
			if (-not $rs -or $rs.private.count -eq 0) {
				[Logger]::Logger.Log("N=$($entry.count): no verified renderer readings (see any renderer-count mismatch warnings above)", "Yellow")
				continue
			}
			[Logger]::Logger.Log(
				("N={0}: {1} renderer reading(s) - private {2} MB median ({3}-{4} MB range); CPU {5}% median ({6}-{7}% range)" -f `
						$entry.count, $rs.private.count, $rs.private.median, $rs.private.min, $rs.private.max, `
						$rs.cpu.median, $rs.cpu.min, $rs.cpu.max),
				"DarkGray")
		}

		$pooled = $this.PooledRendererStats()
		$pooledPrivatePass = $null
		$pooledCpuPass = $null
		if ($pooled.private.count -eq 0) {
			[Logger]::Logger.Log("POOLED per-renderer figure: unknown - no verified renderer readings across any N. Never treat this as a pass.", "Red")
		}
		else {
			$pooledPrivatePass = if ($pooled.private.median -le 80) { "PASS" } else { "FAIL" }
			$pooledCpuPass = if ($pooled.cpu.median -le 1) { "PASS" } else { "FAIL" }
			[Logger]::Logger.Log(
				("POOLED per-renderer (n={0}): {1} MB private median ({2}-{3} MB range, budget <=80MB) -> {4}; {5}% CPU median ({6}-{7}% range, budget <=1%) -> {8}" -f `
						$pooled.private.count, $pooled.private.median, $pooled.private.min, $pooled.private.max, $pooledPrivatePass, `
						$pooled.cpu.median, $pooled.cpu.min, $pooled.cpu.max, $pooledCpuPass),
				"Cyan")
		}

		# --- Cross-check: tree-difference marginal (carries shared-process noise) ---
		[Logger]::Logger.LogDisplay("Tree-difference marginal (CROSS-CHECK only - carries shared-process noise, see the script's module doc)", "Cyan")
		$marginals = [WidgetBudgetReport]::MarginalEntries($this.PerCount)
		foreach ($entry in ($this.PerCount | Where-Object { $_.count -gt 0 -and $_.measured -ne $false } | Sort-Object count)) {
			$marginal = $marginals | Where-Object { $_.count -eq $entry.count } | Select-Object -First 1
			if (-not $marginal) { continue }

			# Old (total(N)-total(0))/N division - kept as info only (it
			# over-states the per-widget cost at low N because it still
			# carries the one-time feed startup, which is why it falls as N
			# rises - see docs/performance/budget-verification.md).
			$cpuDivision = [math]::Round(($entry.cpuMedian - $baseline.cpuMedian) / $entry.count, 3)
			$rssDivision = [math]::Round(($entry.rssMedian - $baseline.rssMedian) / $entry.count, 1)
			$privateDataKnown = ($null -ne $entry.privateMedian) -and ($null -ne $baseline.privateMedian)
			$privateDivisionText = if ($privateDataKnown) {
				"$([math]::Round(($entry.privateMedian - $baseline.privateMedian) / $entry.count, 1)) MB"
			}
			else {
				"unknown"
			}

			if ($marginal.isSteady) {
				# Both totals in the subtraction already include one full
				# copy of the shared feed, so this is a cross-check candidate
				# for the marginal cost of one more widget - but see the
				# module doc: at a low addedWidgets divisor this is noise-
				# dominated by shared-process (browser/gpu-process/utility)
				# movement, which is why the direct per-renderer figure above
				# is now the primary number, not this one.
				$cpuPass = if ($marginal.cpuMarginal -le 1) { "PASS" } else { "FAIL" }
				if ($null -ne $marginal.privateMarginal) {
					$privatePass = if ($marginal.privateMarginal -le 80) { "PASS" } else { "FAIL" }
					$privateSummary = "$($marginal.privateMarginal) MB private/widget ($privatePass, budget <=80MB)"
				}
				else {
					$privatePass = $null
					$privateSummary = "unknown (no private-bytes data)"
				}
				[Logger]::Logger.Log(
					("N={0}: marginal vs N={1} (+{2} widget(s)) -> {3}% CPU/widget ({4}, budget <=1%), {5}, {6} MB working set/widget (info); old division (info only): {7}% CPU, {8} private, {9} MB working set" -f `
							$entry.count, $marginal.prevCount, $marginal.addedWidgets, $marginal.cpuMarginal, $cpuPass, $privateSummary, $marginal.rssMarginal, `
							$cpuDivision, $privateDivisionText, $rssDivision),
					"Green")

				if ($null -ne $pooledCpuPass -and $cpuPass -ne $pooledCpuPass) {
					[Logger]::Logger.Log(
						"DISAGREEMENT: the pooled per-renderer CPU verdict is $pooledCpuPass but the N=$($marginal.prevCount)->N=$($marginal.count) tree-difference cross-check says $cpuPass ($($marginal.cpuMarginal)%/widget) - trust the pooled per-renderer figure, this cross-check carries shared-process noise",
						"Yellow")
				}
				if ($null -ne $pooledPrivatePass -and $null -ne $privatePass -and $privatePass -ne $pooledPrivatePass) {
					[Logger]::Logger.Log(
						"DISAGREEMENT: the pooled per-renderer private-bytes verdict is $pooledPrivatePass but the N=$($marginal.prevCount)->N=$($marginal.count) tree-difference cross-check says $privatePass ($($marginal.privateMarginal) MB/widget) - trust the pooled per-renderer figure, this cross-check carries shared-process noise",
						"Yellow")
				}
			}
			else {
				# First non-zero N: this delta from the baseline still
				# carries the one-time feed startup cost, so it is not
				# budget-checked as a per-widget number here - see the
				# feed-startup line below, which isolates it using a later
				# steady marginal when one is available.
				$marginalPrivateText = if ($null -ne $marginal.privateMarginal) { "$($marginal.privateMarginal) MB" } else { "unknown" }
				[Logger]::Logger.Log(
					("N={0}: raw delta from baseline (+{1} widget(s), includes one-time feed startup - not budget-checked) -> {2}% CPU, {3} private, {4} MB working set; old division (info only): {5}% CPU, {6} private, {7} MB working set" -f `
							$entry.count, $marginal.addedWidgets, $marginal.cpuMarginal, $marginalPrivateText, $marginal.rssMarginal, `
							$cpuDivision, $privateDivisionText, $rssDivision),
					"Yellow")
			}
		}

		# One-time shared-feed startup cost (not charged to any single
		# widget): the first non-zero N's raw delta from the baseline, minus
		# what a steady per-widget marginal (from a later, already-widget-
		# carrying pair) says that many widgets should have cost on their
		# own - the remainder is the feed's once-per-run startup.
		$firstNonZero = $marginals | Select-Object -First 1
		$steadyReference = $marginals | Where-Object { $_.isSteady } | Select-Object -First 1
		if ($firstNonZero) {
			if ($steadyReference) {
				$feedCpu = [math]::Round(($firstNonZero.cpuMarginal - $steadyReference.cpuMarginal) * $firstNonZero.addedWidgets, 3)
				$feedRss = [math]::Round(($firstNonZero.rssMarginal - $steadyReference.rssMarginal) * $firstNonZero.addedWidgets, 1)
				$feedPrivateText = if (($null -ne $firstNonZero.privateMarginal) -and ($null -ne $steadyReference.privateMarginal)) {
					"$([math]::Round(($firstNonZero.privateMarginal - $steadyReference.privateMarginal) * $firstNonZero.addedWidgets, 1)) MB"
				}
				else {
					"unknown (no private-bytes data)"
				}
				[Logger]::Logger.Log(
					("One-time shared-feed startup (not charged to any single widget): {0}% CPU, {1} private, {2} MB working set - N={3}'s raw delta from baseline minus the N={4}-vs-N={5} steady per-widget marginal x {6} widget(s)" -f `
							$feedCpu, $feedPrivateText, $feedRss, $firstNonZero.count, $steadyReference.count, $steadyReference.prevCount, $firstNonZero.addedWidgets),
					"Cyan")
			}
			else {
				[Logger]::Logger.Log(
					"one-time shared-feed startup cost: not computable - only one non-baseline count (N=$($firstNonZero.count)) was measured, so there is no steady per-widget marginal to subtract from it. Add at least one more non-baseline -Counts value (e.g. 0,1,2) to separate it from the per-widget cost",
					"Yellow")
			}
		}
	}

	# Writes (or overwrites) one JSON file for this run. The path is chosen
	# once, on the first call, and cached in $this.SavedPath so every later
	# call - including the incremental flush after each N's AddCount and any
	# on-failure flush from the script's top-level catch - lands on the same
	# file instead of one timestamped file per N. `partial: true` unless the
	# caller has set `$this.Complete = $true` (only once the whole run
	# finishes successfully), so a run that failed mid-way is visibly
	# incomplete rather than indistinguishable from a normal finished result.
	[string] Save() {
		if (-not $this.SavedPath) {
			$outDir = Join-Path $this.RepoRoot "target\perf\results"
			New-Item -ItemType Directory -Force -Path $outDir | Out-Null
			$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
			$this.SavedPath = Join-Path $outDir "widget-perf-$($this.Kind)-$($this.Mode)-$stamp.json"
		}
		@{
			machine                               = $this.Machine
			kind                                  = $this.Kind
			mode                                  = $this.Mode
			externalLoadDeviationThresholdPercent = $this.ExternalLoadDeviationThresholdPercent
			externalLoadAbsoluteCeilingPercent    = $this.ExternalLoadAbsoluteCeilingPercent
			# Whether every window's externalLoad.isContaminated below is the
			# run's final, baseline-relative decision (see
			# FinalizeExternalLoadExclusions) or still the provisional,
			# absolute-ceiling-only decision made as each window was captured
			# - true only once the whole run has been sampled; a mid-run
			# failure's flush leaves this false, and provisionalIsContaminated
			# on each window equals isContaminated in that case.
			externalLoadFinalized                 = $this.ExternalLoadFinalized
			partial                               = (-not $this.Complete)
			perCount                              = $this.PerCount
		} | ConvertTo-Json -Depth 12 | Set-Content -Path $this.SavedPath -Encoding UTF8
		return $this.SavedPath
	}
}

# Pre-flight checks for conditions that silently invalidate a run rather
# than failing it: a UI exe that cannot load its frontend (every window is an
# Edge error page, so the widget body is never rendered or measured), and an
# agent the UI will not trust (the widget feed then runs the in-process
# fallback collectors inside uplink-ui, see ui/src-tauri/src/ipc/pillars/
# fallback.rs, which dominates the widget's measured cost).
class WidgetRunPreflight {
	# ui/src-tauri/tauri.conf.json `build.devUrl`.
	static [int]$DevServerPort = 1420
	static [string]$AgentServiceName = "ArcaneUplinkAgent"

	# Only a bare `cargo build -p uplink-ui` (no `tauri/custom-protocol`
	# feature) has no embedded frontend and loads `devUrl` instead - both
	# `cargo xtask build` and `cargo xtask build --release` (item 7-6) pass
	# that feature and embed the frontend. Embedded builds carry Vite's
	# hashed entry chunk path as an asset key.
	static [bool] HasEmbeddedFrontend([string]$uiExe) {
		try {
			$bytes = [System.IO.File]::ReadAllBytes($uiExe)
			$text = [System.Text.Encoding]::ASCII.GetString($bytes)
			return [regex]::IsMatch($text, "/assets/index-[A-Za-z0-9_-]{6,}\.js")
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	static [bool] DevServerListening() {
		$listener = Get-NetTCPConnection -State Listen -LocalPort ([WidgetRunPreflight]::DevServerPort) -ErrorAction SilentlyContinue
		return $null -ne $listener
	}

	static [bool] IsElevated() {
		$principal = New-Object System.Security.Principal.WindowsPrincipal([System.Security.Principal.WindowsIdentity]::GetCurrent())
		return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	# Returns "embedded", "dev-server" or $null (no frontend reachable).
	static [string] FrontendSource([string]$uiExe) {
		if ([WidgetRunPreflight]::HasEmbeddedFrontend($uiExe)) { return "embedded" }
		if ([WidgetRunPreflight]::DevServerListening()) { return "dev-server" }
		return $null
	}

	# Release builds only trust a SYSTEM/Administrators-owned agent pipe
	# (ui/src-tauri/src/ipc/mod.rs `server_trust`); debug builds also trust
	# a console agent running as the current user.
	static [string] ExpectedFeedRoute([string]$uiExe, [bool]$skipAgent) {
		$service = Get-Service -Name ([WidgetRunPreflight]::AgentServiceName) -ErrorAction SilentlyContinue
		if ($service -and $service.Status -eq "Running") { return "agent" }
		if ($uiExe -match "\\debug\\") { return "agent" }
		if (-not $skipAgent -and [WidgetRunPreflight]::IsElevated()) { return "agent" }
		return "fallback"
	}
}

# Enables close-to-tray on a freshly-launched host process via WebView2's
# Chrome DevTools Protocol (CDP), so the script's own "hide the main window"
# step (Close-ArcaneUplinkWindowToTray, below) exercises the app's real
# close-to-tray guard (`ui/src-tauri/src/tray.rs`
# `register_window_close_guard`) instead of bypassing item 7-1's WebView2
# `SetIsVisible` fix with a raw window call. Close-to-tray's
# enabled/confirmed state normally lives in the frontend's persisted
# `localStorage` (`ui/src/app/store/uiStore.ts`), which this script has no
# way to seed without driving the UI - so instead it calls the exact Tauri
# command the Settings toggle calls
# (`ui/src/app/ipc/client.ts` `setCloseToTrayEnabled` ->
# `set_close_to_tray_enabled`) directly, via
# `window.__TAURI_INTERNALS__.invoke(...)` in the main window's own page
# context (`@tauri-apps/api`'s `invoke()` is a thin wrapper over that global -
# see `ui/node_modules/@tauri-apps/api/core.js`). WebView2 is told to open
# the CDP port via the `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` environment
# variable, set before every host process launch
# (WidgetProcessController.StartUi) - a documented WebView2/CDP automation
# technique (used by Playwright's WebView2 support and the `tauri-cdp`
# template), not a private API.
class WebViewDevTools {
	# Arbitrary fixed port: only one uplink-ui host process runs at a time
	# (WidgetProcessController serialises StopUi/StartUi per N), so nothing
	# else contends for it.
	static [int]$Port = 17845

	# Passed via WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS before every host
	# process launch.
	static [string] BrowserArguments() {
		return "--remote-debugging-port=$([WebViewDevTools]::Port)"
	}

	# The main window's CDP page target - identified by not being a widget
	# window (`ui/src/app/routes.tsx`: widget windows navigate to
	# `/widget/:id`, the main window stays at `/`) - or $null if the CDP
	# port isn't listening yet, or no matching target exists yet (WebView2
	# subprocess/document creation both take a moment after the host process
	# starts).
	static [string] FindMainWindowWebSocketUrl() {
		try {
			$targets = Invoke-RestMethod -Uri "http://127.0.0.1:$([WebViewDevTools]::Port)/json" -TimeoutSec 3 -ErrorAction Stop
			$main = $targets | Where-Object { $_.type -eq "page" -and $_.url -notlike "*/widget/*" } | Select-Object -First 1
			if ($main) { return $main.webSocketDebuggerUrl }
			return $null
		}
		catch {
			return $null
		}
	}

	# Runs `expression` in the page behind `webSocketUrl` via CDP
	# `Runtime.evaluate` (awaiting its promise, returned by value) and
	# returns the decoded response object, or $null on any failure (socket
	# error, timeout). A 10s deadline covers connect+send+receive together -
	# the expression itself is a single fast IPC round-trip, never a long
	# task.
	static [psobject] Evaluate([string]$webSocketUrl, [string]$expression) {
		$socket = [System.Net.WebSockets.ClientWebSocket]::new()
		$cts = [System.Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(10))
		try {
			$socket.ConnectAsync([uri]$webSocketUrl, $cts.Token).GetAwaiter().GetResult()
			$request = @{
				id     = 1
				method = "Runtime.evaluate"
				params = @{ expression = $expression; awaitPromise = $true; returnByValue = $true }
			} | ConvertTo-Json -Depth 6 -Compress
			$sendBytes = [System.Text.Encoding]::UTF8.GetBytes($request)
			$socket.SendAsync([ArraySegment[byte]]::new($sendBytes), [System.Net.WebSockets.WebSocketMessageType]::Text, $true, $cts.Token).GetAwaiter().GetResult() | Out-Null

			$buffer = New-Object byte[] 16384
			$received = New-Object System.Text.StringBuilder
			do {
				$result = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $cts.Token).GetAwaiter().GetResult()
				$received.Append([System.Text.Encoding]::UTF8.GetString($buffer, 0, $result.Count)) | Out-Null
			} while (-not $result.EndOfMessage)

			return ($received.ToString() | ConvertFrom-Json)
		}
		catch {
			[Logger]::Logger.Log("CDP evaluate against $webSocketUrl failed: $($PSItem.ToString())", "DarkGray")
			return $null
		}
		finally {
			$cts.Dispose()
			$socket.Dispose()
		}
	}

	# Polls for the CDP port and main-window target, then calls the same
	# Tauri command the Settings page's close-to-tray toggle calls. Returns
	# $true only once the Rust side confirms `applied: true`
	# (`ui/src-tauri/src/tray.rs` `set_close_to_tray_enabled` - `applied` is
	# false whenever tray icon creation itself failed, in which case no
	# amount of retrying changes the answer, so this returns $false as soon
	# as that response is seen rather than retrying out the full timeout).
	static [bool] EnableCloseToTray([int]$timeoutSeconds) {
		$expression = "window.__TAURI_INTERNALS__.invoke('set_close_to_tray_enabled', { enabled: true }).then(function(r) { return JSON.stringify(r); })"
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			$wsUrl = [WebViewDevTools]::FindMainWindowWebSocketUrl()
			if ($wsUrl) {
				$response = [WebViewDevTools]::Evaluate($wsUrl, $expression)
				if ($response -and $response.result -and -not $response.result.exceptionDetails -and $response.result.result.type -eq "string") {
					$applied = ($response.result.result.value | ConvertFrom-Json).applied
					if ($applied) { return $true }
					[Logger]::Logger.Log("set_close_to_tray_enabled returned applied=false - no tray icon was created on this machine, so the close guard can never activate (see ui/src-tauri/src/tray.rs module doc)", "Yellow")
					return $false
				}
			}
			Start-Sleep -Milliseconds 500
		}
		[Logger]::Logger.Log("could not reach the app's IPC bridge over CDP (port $([WebViewDevTools]::Port)) within ${timeoutSeconds}s", "Yellow")
		return $false
	}
}

# Decides whether one "window found, IsWindowVisible false" observation is
# confirmed proof the main window was hidden to the tray (WM_CLOSE handled by
# `ui/src-tauri/src/tray.rs`'s close guard), or is instead the same transient
# state Win32's own `DestroyWindow` produces on a real app quit: MSDN
# documents that `DestroyWindow` hides a window (`ShowWindow(SW_HIDE)`)
# *before* destroying it, so a window on its way out satisfies "handle still
# exists, `IsWindowVisible` false" for a brief instant too. The old check
# treated that single instant as proof, which is why a real app-quit bug
# (2026-09-20) surfaced 30+ seconds later as a misleading "exited during the
# sampling window" instead of being caught immediately at the hide step.
#
# Confirmed only when, after a short settle delay, the process is still
# alive, the SAME window handle is still found for it, Win32 `IsWindow`
# still reports that handle a valid (not-yet-destroyed) window, and it is
# still not visible. A window merely hidden to the tray stays exactly that
# way indefinitely; a window on its way out fails at least one of these
# within the delay - most decisively `IsWindow`, since `DestroyWindow`
# invalidates the handle the moment destruction actually completes, which a
# hidden-but-alive window's handle never does. Pure decision over
# already-captured booleans, so it is unit-testable without a live window -
# see scripts/perf/tests/HideToTrayConfirmation.Tests.ps1.
class HideToTrayConfirmation {
	static [psobject] Evaluate(
		[bool]$processAlive,
		[bool]$windowFoundAgain,
		[bool]$sameHandle,
		[bool]$stillInvisible,
		[bool]$isWindowValid
	) {
		if (-not $processAlive) {
			return [pscustomobject]@{ confirmed = $false; reason = "the process exited during the settle delay - a real quit, not a hide to tray" }
		}
		if (-not $isWindowValid) {
			return [pscustomobject]@{ confirmed = $false; reason = "Win32 IsWindow reports the handle is no longer a valid window - it was destroyed, not merely hidden to the tray (DestroyWindow hides a window before destroying it, which is exactly what this check exists to catch)" }
		}
		if (-not $windowFoundAgain -or -not $sameHandle) {
			return [pscustomobject]@{ confirmed = $false; reason = "the main window could no longer be found by the same handle on re-check" }
		}
		if (-not $stillInvisible) {
			return [pscustomobject]@{ confirmed = $false; reason = "the window became visible again on re-check" }
		}
		return [pscustomobject]@{ confirmed = $true; reason = $null }
	}
}

#endregion Classes

#region Native window hiding
#
# Plain functions, not a class method: Add-Type registers
# ArcaneUplinkPerf.User32 at runtime, and PowerShell classes resolve the
# types their method bodies reference ahead of time (see PerfCommon.psm1's
# own doc comment on the same constraint) - a class method calling a
# runtime-registered Add-Type type fails the same "Unable to find type" way
# a cross-file class reference does. Plain functions resolve type literals
# when they run, not when the script is parsed, so this works.

function Register-ArcaneUplinkPerfNative {
	if (-not ("ArcaneUplinkPerf.TopLevelWindows" -as [type])) {
		Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace ArcaneUplinkPerf {
	public class TopLevelWindow {
		public IntPtr Handle;
		public string Title;
		public bool Visible;
	}

	public static class TopLevelWindows {
		private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
		[DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
		[DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
		[DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hWnd);
		[DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr hWnd, uint cmd);
		[DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int max);
		[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
		// Whether hWnd is still a valid (not-yet-destroyed) window - the
		// decisive signal [HideToTrayConfirmation] uses to tell "hidden to
		// the tray" apart from "on its way out via DestroyWindow", which
		// hides a window before invalidating its handle.
		[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);

		// Unowned, titled top-level windows of one process (GW_OWNER = 4).
		public static List<TopLevelWindow> ForProcess(uint processId) {
			var found = new List<TopLevelWindow>();
			EnumWindows((hWnd, lParam) => {
				uint owner;
				GetWindowThreadProcessId(hWnd, out owner);
				if (owner != processId || GetWindow(hWnd, 4) != IntPtr.Zero) return true;
				var title = new StringBuilder(256);
				GetWindowText(hWnd, title, title.Capacity);
				if (title.Length == 0) return true;
				found.Add(new TopLevelWindow { Handle = hWnd, Title = title.ToString(), Visible = IsWindowVisible(hWnd) });
				return true;
			}, IntPtr.Zero);
			return found;
		}
	}
}
'@
	}
}

# Title of the main window (ui/src-tauri/tauri.conf.json, label "main").
# Widget windows are titled "Arcane Uplink widget" (widgets/host.rs), so the
# match must be exact.
$script:MainWindowTitle = "Arcane Uplink"

# WM_CLOSE, per this script's own .NOTES on why - not a raw
# ShowWindow(SW_HIDE), which bypasses item 7-1's WebView2 SetIsVisible fix
# entirely (that fix is only wired into the app's own hide/show paths, one
# of which is the close-to-tray guard this drives). Found by exact title,
# not by Process.MainWindowHandle: that returns the first visible unowned
# window in Z-order, which is a widget window as soon as one is open, so
# targeting it left the main window untouched (and a widget hidden) for
# every N > 0.
$script:WM_CLOSE = 0x0010

# How long a "window found, not visible" candidate must keep holding after
# it is first observed before [HideToTrayConfirmation] trusts it (see that
# class's own doc comment for why the raw observation alone is not proof).
# 750ms is comfortably longer than DestroyWindow's own hide-then-destroy
# sequence (which completes on the UI thread with no I/O in between) while
# adding only one extra beat to the existing 300ms poll cadence below.
$script:HideConfirmationSettleMs = 750

# Enables close-to-tray over CDP ([WebViewDevTools]) and posts WM_CLOSE to
# the main window so `ui/src-tauri/src/tray.rs`'s close guard hides it
# instead of quitting the app. Returns $true once the window is confirmed
# hidden - see [HideToTrayConfirmation] for what "confirmed" requires beyond
# the raw "still present, IsWindowVisible false" observation; $false if the
# main window was never found, close-to-tray could not be enabled, or no
# candidate observation was ever confirmed within $TimeoutSeconds (the
# caller measures with the window as-is in that case). Fails the whole
# script loudly - not just this function - if the process exits (whether
# right after WM_CLOSE or during a confirmation settle delay) instead of
# staying hidden: that means close-to-tray reported enabled but the guard did
# not actually fire, which would otherwise make every subsequent N in this
# run silently measure a freshly relaunched (never-hidden) window.
function Close-ArcaneUplinkWindowToTray([int]$ProcessId, [int]$TimeoutSeconds) {
	Register-ArcaneUplinkPerfNative
	$deadline = (Get-Date).AddSeconds($TimeoutSeconds)

	$main = $null
	while (-not $main -and (Get-Date) -lt $deadline) {
		$main = [ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
			Where-Object { $_.Title -ceq $script:MainWindowTitle } |
			Select-Object -First 1
		if (-not $main) { Start-Sleep -Milliseconds 500 }
	}
	if (-not $main) { return $false }

	$remaining = [math]::Max(1, [int](($deadline - (Get-Date)).TotalSeconds))
	if (-not [WebViewDevTools]::EnableCloseToTray($remaining)) {
		[Logger]::Logger.Log("close-to-tray could not be enabled via CDP - skipping WM_CLOSE (it would quit the app instead of hiding it)", "Yellow")
		return $false
	}

	[ArcaneUplinkPerf.TopLevelWindows]::PostMessage($main.Handle, $script:WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null

	while ((Get-Date) -lt $deadline) {
		if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
			[ScriptControl]::StopOnFailure("uplink-ui (PID $ProcessId) exited after WM_CLOSE instead of hiding to the tray - close-to-tray reported enabled but the close guard did not fire (see ui/src-tauri/src/tray.rs register_window_close_guard)")
		}
		$stillMain = [ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
			Where-Object { $_.Title -ceq $script:MainWindowTitle } |
			Select-Object -First 1
		if ($stillMain -and -not $stillMain.Visible) {
			# Candidate observation only - see [HideToTrayConfirmation]'s own
			# doc comment for why this exact condition is also satisfied for
			# an instant by a window on its way out via DestroyWindow. Settle
			# briefly, then require it to still hold before trusting it.
			Start-Sleep -Milliseconds $script:HideConfirmationSettleMs
			$processAlive = [bool](Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)
			$isWindowValid = $processAlive -and [ArcaneUplinkPerf.TopLevelWindows]::IsWindow($stillMain.Handle)
			$confirmMain = if ($processAlive) {
				[ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
					Where-Object { $_.Title -ceq $script:MainWindowTitle } |
					Select-Object -First 1
			}
			else {
				$null
			}
			$windowFoundAgain = [bool]$confirmMain
			$sameHandle = $windowFoundAgain -and ($confirmMain.Handle -eq $stillMain.Handle)
			$stillInvisible = $windowFoundAgain -and -not $confirmMain.Visible

			$confirmation = [HideToTrayConfirmation]::Evaluate($processAlive, $windowFoundAgain, $sameHandle, $stillInvisible, $isWindowValid)
			if ($confirmation.confirmed) { return $true }

			if (-not $processAlive) {
				[ScriptControl]::StopOnFailure("uplink-ui (PID $ProcessId) exited while this script was confirming it had hidden to the tray - close-to-tray reported enabled but the close guard did not fire (see ui/src-tauri/src/tray.rs register_window_close_guard); this is exactly the DestroyWindow-hides-before-destroying race this confirmation step exists to catch, caught now instead of surfacing later as a misleading sampling-window failure")
			}
			[Logger]::Logger.Log("hide-to-tray candidate not confirmed ($($confirmation.reason)) - continuing to poll rather than trust a single observation", "Yellow")
		}
		Start-Sleep -Milliseconds 300
	}
	return $false
}

# Titles and visibility of the host's top-level windows, recorded with each
# result so a run shows which windows were actually on screen.
function Get-ArcaneUplinkWindows([int]$ProcessId) {
	Register-ArcaneUplinkPerfNative
	return @([ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
		Where-Object { $_.Title -like "$($script:MainWindowTitle)*" } |
		ForEach-Object { [pscustomobject]@{ title = $_.Title; visible = $_.Visible } })
}

#endregion Native window hiding

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - widget performance budget harness", "Cyan")

	# Printed before anything else runs, so the operator can notice something
	# genuinely heavy before waiting 8 minutes to find out it cost a window.
	# A short two-second start/end diff of every process, reusing the same
	# [ExternalLoadAnalyzer] the real sampling windows use. Deliberately
	# checked only against -ExternalLoadAbsoluteCeilingPercent, not a
	# baseline (there is no run yet to have one): a normal desktop's idle
	# background apps (a tray widget engine, a chat client, a game launcher,
	# an editor) commonly sum to a steady 10-20% of one core and are not
	# something the operator needs to close - only something well past that,
	# e.g. an active build or a large file operation, is worth flagging here.
	# Honest limitation: this cannot see a heavy load that starts only after
	# this 2-second probe, and if the machine stays uniformly loaded for the
	# whole run afterwards, the run's own relative check cannot see it either
	# (see [ExternalLoadAnalyzer]'s own doc comment) - a quiet-looking probe
	# does not guarantee a clean run.
	[Logger]::Logger.Log("checking for processes already burning CPU before this run starts...", "DarkGray")
	$preflightStart = [ExternalProcessSampler]::CaptureAll()
	Start-Sleep -Seconds 2
	$preflightEnd = [ExternalProcessSampler]::CaptureAll()
	$preflightRows = [ExternalLoadAnalyzer]::Diff($preflightStart, $preflightEnd, @($PID))
	$preflightEval = [ExternalLoadAnalyzer]::Evaluate($preflightRows, 2.0)
	if ($preflightEval.externalCpuPercentOfOneCore -gt $ExternalLoadAbsoluteCeilingPercent) {
		$preflightOffenders = ($preflightEval.offendingProcesses | ForEach-Object { "$($_.name) ($($_.cpuPercentOfOneCore)%)" }) -join ", "
		[Logger]::Logger.LogDisplay(
			"WARNING: something is burning a lot of CPU right now - $($preflightEval.externalCpuPercentOfOneCore)% of one core ($preflightOffenders), above the $($ExternalLoadAbsoluteCeilingPercent)% absolute ceiling. A normal desktop's idle background apps are fine and will not invalidate a run - this only fires on genuinely heavy load (e.g. a build compiling). If it is transient, consider waiting for it to finish before starting an ~8-minute run; if it stays this heavy for the whole run, the run's own relative outlier check cannot see it either (a uniformly busy machine looks unremarkable compared to itself) - see scripts/perf/README.md's Contaminated windows section.",
			"Yellow")
	}

	# Validated first, before touching a single process: a bad -Counts value
	# (out of range, non-numeric, no 0 baseline) must never launch anything -
	# see [WidgetCountsParser]'s own doc comment for the -File/-Command shapes
	# this handles and the misparse it replaces.
	$parsedCounts = [WidgetCountsParser]::Parse($Counts)

	if ([WidgetRunPreflight]::IsElevated() -and -not $AllowVisibleMainWindow) {
		[ScriptControl]::StopOnFailure(
			"this shell is elevated (Administrator) - the WebView2 Runtime ignores the " + `
				"WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS environment variable (and other user-scoped CDP " + `
				"overrides) for an elevated host process, by design (MicrosoftEdge/WebView2Feedback#5640, " + `
				"#5718) - only an HKLM policy or the WebView2 API are honored elevated, so this script's " + `
				"close-to-tray step can never reach the app over CDP here and every N would silently " + `
				"measure the main window visible instead of hidden. Run from a non-elevated shell (the " + `
				"agent route trusts a non-elevated console agent in a debug build - see -SkipAgent), or " + `
				"pass -AllowVisibleMainWindow to measure with the main window visible anyway, understanding " + `
				"every N's total (including the N=0 baseline) will include the visible-window cost instead " + `
				"of the hidden-tray cost this harness otherwise measures")
	}

	# Refuse to start at all while an uplink-ui/Arcane Uplink process is
	# already running - checked before touching a single process, same as
	# the elevation check above. See [InstancePrecondition]'s own doc
	# comment for why: this used to be the moment
	# [WidgetProcessController]::StopUi force-killed that process without
	# knowing whether it was this run's own.
	$existingUi = @(Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue)
	$instanceCheck = [InstancePrecondition]::Evaluate($existingUi)
	if ($instanceCheck.mustAbort) {
		[ScriptControl]::StopOnFailure($instanceCheck.message)
	}

	if (-not $UiExe) {
		$release = Join-Path $repoRoot "target\release\uplink-ui.exe"
		$debug = Join-Path $repoRoot "target\debug\uplink-ui.exe"
		if (Test-Path $release) { $UiExe = $release }
		elseif (Test-Path $debug) { $UiExe = $debug }
	}
	if (-not $UiExe -or -not (Test-Path $UiExe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: cargo xtask build (or cargo xtask dev for a debug build)")
	}

	if (-not $SkipAgent -and -not $AgentExe) {
		foreach ($candidate in @("target\dev-agent\uplink-agent.exe", "target\debug\uplink-agent.exe", "target\release\uplink-agent.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $AgentExe = $full; break }
		}
	}
	if (-not $SkipAgent -and (-not $AgentExe -or -not (Test-Path $AgentExe)) -and -not (Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue)) {
		[ScriptControl]::StopOnFailure("uplink-agent not found and none is running. Build it first (cargo xtask agent, or cargo build -p uplink-agent), or pass -SkipAgent to measure widgets against a disconnected feed")
	}

	$frontendSource = [WidgetRunPreflight]::FrontendSource($UiExe)
	if (-not $frontendSource) {
		[ScriptControl]::StopOnFailure("$UiExe has no embedded frontend and nothing listens on localhost:$([WidgetRunPreflight]::DevServerPort) - every window would be an error page. Build an embedded one: pnpm --dir ui tauri build --no-bundle")
	}
	if ($frontendSource -eq "dev-server") {
		[Logger]::Logger.Log("frontend comes from the Vite dev server (unminified, StrictMode dev build) - not representative of a release build", "Yellow")
	}
	$feedRoute = [WidgetRunPreflight]::ExpectedFeedRoute($UiExe, [bool]$SkipAgent)
	if ($feedRoute -eq "fallback") {
		[Logger]::Logger.Log("a release UI only trusts a SYSTEM/Administrators agent: with no running $([WidgetRunPreflight]::AgentServiceName) service and a non-elevated shell, the widget feed runs the in-process fallback collectors inside uplink-ui (host CPU/RSS). Run elevated or install the service to measure the agent route", "Yellow")
	}

	$machine = [MachineState]::Capture()
	$machine.frontendSource = $frontendSource
	$machine.expectedFeedRoute = $feedRoute
	$machine.elevated = [WidgetRunPreflight]::IsElevated()
	$machine.allowVisibleMainWindow = [bool]$AllowVisibleMainWindow
	$machine.agentStartFailed = $false
	$machine.agentStartFailureReason = $null
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores", "DarkGray")
	[Logger]::Logger.Log("kind=$Kind mode=$Mode counts=$($parsedCounts -join ',') UiExe=$UiExe", "DarkGray")

	$identifier = [UiProcessSampler]::Identifier
	$appConfigDir = Join-Path $env:APPDATA $identifier
	$widgetsJsonPath = Join-Path $appConfigDir "widgets.json"
	$trayJsonPath = Join-Path $appConfigDir "tray.json"
	[Logger]::Logger.Log("widgets config: $widgetsJsonPath", "DarkGray")
	[Logger]::Logger.Log("tray settings: $trayJsonPath", "DarkGray")

	$configWriter = [WidgetConfigWriter]::new($widgetsJsonPath)
	$configWriter.Backup()

	# The hide-to-tray step below persists close-to-tray to this file (see
	# ui/src-tauri/src/tray_settings.rs and this script's own module doc,
	# "Three operational defects") - backed up/restored with the identical
	# guarantee widgets.json already gets, via the same [FileBackup] class.
	$trayBackup = [FileBackup]::new($trayJsonPath, "tray.json")
	$trayBackup.Backup()

	# Freshly stamped every run - never a fixed, reused path - so a
	# differently-versioned uplink-agent build never reopens another build's
	# database (see [WidgetProcessController]::EnsureAgent's own doc
	# comment). Deleted again by CleanupAgentData() once this run is done.
	$agentDataDir = Join-Path $repoRoot "target\perf\widget-agent-data-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
	$controller = [WidgetProcessController]::new($UiExe, $AgentExe, [bool]$SkipAgent, $agentDataDir)

	$report = [WidgetBudgetReport]::new($repoRoot, $machine, $Kind, $Mode, $ExternalLoadDeviationThresholdPercent, $ExternalLoadAbsoluteCeilingPercent)

	try {
		$controller.EnsureAgent()
		$machine.agentStartFailed = $controller.AgentStartFailed
		$machine.agentStartFailureReason = $controller.AgentStartFailureReason

		foreach ($count in $parsedCounts) {
			[Logger]::Logger.Log("--- N=$count ---", "Cyan")
			$controller.StopUi()
			$configWriter.WriteWidgets($Kind, $Mode, $count)
			$launchedProcess = $controller.StartUi()

			# Bind to the exact process this script just launched - never
			# discover by name (see [UiProcessSampler]::BindToProcess's own
			# doc comment for the defect this replaces). The 30s window here
			# is not "wait for it to appear" (StartUi's -PassThru already
			# gives the PID immediately) but "give a launch failure or an
			# immediate single-instance-plugin exit time to show up" - see
			# ui/src-tauri/src/lib.rs's tauri_plugin_single_instance.
			$sampler = [UiProcessSampler]::new()
			$discovered = $false
			$deadline = (Get-Date).AddSeconds(30)
			while ((Get-Date) -lt $deadline) {
				if ($sampler.BindToProcess($launchedProcess)) { $discovered = $true; break }
				Start-Sleep -Milliseconds 500
			}
			if (-not $discovered) {
				$launchedProcess.Refresh()
				$exitDetail = if ($launchedProcess.HasExited) { "exited with code $($launchedProcess.ExitCode)" } else { "is still running but never came up cleanly" }
				[ScriptControl]::StopOnFailure("uplink-ui (PID $($launchedProcess.Id)) $exitDetail within 30s of launch (N=$count) - the up-front check above already ruled out another instance already running, so check for a launch failure (bad -UiExe, missing dependency) instead")
			}

			$hidden = Close-ArcaneUplinkWindowToTray $sampler.HostProcessId 30
			if (-not $hidden) {
				if (-not $AllowVisibleMainWindow) {
					[ScriptControl]::StopOnFailure("could not hide the main window via close-to-tray within 30s (N=$count) - aborting instead of silently measuring it visible (see the .NOTES on WebView2/CDP and elevation for the likely cause). Pass -AllowVisibleMainWindow to measure with it visible anyway")
				}
				[Logger]::Logger.Log("could not hide the main window via close-to-tray within 30s (N=$count) - -AllowVisibleMainWindow was passed, so measuring with it visible as requested", "Yellow")
			}

			Start-Sleep -Seconds $SettleSeconds

			$results = New-Object System.Collections.Generic.List[psobject]
			for ($i = 1; $i -le $Repeats; $i++) {
				[Logger]::Logger.Log("N=$count window $i/$Repeats (${WindowSeconds}s)", "DarkGray")
				$breakdownStart = [ProcessBreakdown]::Capture($sampler.HostProcessId, $identifier)
				$externalStart = [ExternalProcessSampler]::CaptureAll()
				$result = $sampler.SampleWindow($WindowSeconds)
				if ($null -eq $result) {
					# Distinguishes "the host exited" (with its exit code, if
					# obtainable) from "sampling itself threw" - never the
					# single guessed "did the app exit?" this replaced. See
					# [SampleFailureClassifier]'s own doc comment.
					$cause = if ($sampler.LastFailure) { $sampler.LastFailure.message } else { "unknown - SampleWindow returned `$null without recording why (this is a bug in SampleWindow itself, please report it)" }
					[ScriptControl]::StopOnFailure("sampling window $i failed for N=$count - $cause")
				}
				$breakdownEnd = [ProcessBreakdown]::Capture($sampler.HostProcessId, $identifier)
				$externalEnd = [ExternalProcessSampler]::CaptureAll()
				$processes = [ProcessBreakdown]::Diff($breakdownStart, $breakdownEnd, $result.wallSeconds)

				# Defect 2: this app's own tree (both ends, in case a
				# renderer was born or exited mid-window) plus this script's
				# own PowerShell process never count as "external" load.
				$excludePids = @(@($breakdownStart.Keys) + @($breakdownEnd.Keys) + $PID | Select-Object -Unique)
				$externalDiffRows = [ExternalLoadAnalyzer]::Diff($externalStart, $externalEnd, $excludePids)
				$externalLoad = [ExternalLoadAnalyzer]::Evaluate($externalDiffRows, $result.wallSeconds)
				# Provisional contamination decision only: this run's own
				# baseline does not exist yet (it needs every window in the
				# run - see [WidgetBudgetReport]::FinalizeExternalLoadExclusions,
				# called once every N has been sampled), so only the absolute
				# safety net applies here. `provisionalIsContaminated` is set
				# once, here, and never touched again - the final judgment
				# overwrites `isContaminated` below in place, leaving this
				# field as the honest record of what was decided in-run (see
				# the JSON's `externalLoadFinalized` flag for whether that
				# overwrite has happened yet).
				$provisionalIsContaminated = ($externalLoad.externalCpuPercentOfOneCore -gt $ExternalLoadAbsoluteCeilingPercent)
				$externalLoad | Add-Member -NotePropertyName provisionalIsContaminated -NotePropertyValue $provisionalIsContaminated
				$externalLoad | Add-Member -NotePropertyName isContaminated -NotePropertyValue $provisionalIsContaminated
				$externalLoad | Add-Member -NotePropertyName baselineExternalCpuPercentOfOneCore -NotePropertyValue $null
				$externalLoad | Add-Member -NotePropertyName deviationFromBaselinePercent -NotePropertyValue $null

				# Defect 1: renderer-role rows are the direct per-widget
				# measurement - see [RendererCostAnalyzer]'s own doc comment.
				$rendererRows = [RendererCostAnalyzer]::RendererRows($processes)
				$rendererCountOk = [RendererCostAnalyzer]::AssertExpectedRendererCount($rendererRows, $count, $i)
				$rendererReadings = if ($rendererCountOk) { [RendererCostAnalyzer]::PerRendererReadings($rendererRows, $count) } else { @() }

				$result | Add-Member -NotePropertyName processes -NotePropertyValue $processes
				$result | Add-Member -NotePropertyName windows -NotePropertyValue (Get-ArcaneUplinkWindows $sampler.HostProcessId)
				$result | Add-Member -NotePropertyName externalLoad -NotePropertyValue $externalLoad
				$result | Add-Member -NotePropertyName rendererCountOk -NotePropertyValue $rendererCountOk
				$result | Add-Member -NotePropertyName rendererReadings -NotePropertyValue $rendererReadings
				foreach ($row in $processes) {
					[Logger]::Logger.Log(("  {0,-40} pid {1,-6} {2,6}% CPU {3,7} MB RSS {4,7} MB private" -f $row.role, $row.pid, $row.cpuPercentOfOneCore, $row.rssMb, $row.privateMb), "DarkGray")
				}
				foreach ($window in $result.windows) {
					[Logger]::Logger.Log(("  window '{0}' visible={1}" -f $window.title, $window.visible), "DarkGray")
				}
				if ($externalLoad.isContaminated) {
					$offenderText = ($externalLoad.offendingProcesses | ForEach-Object { "$($_.name) ($($_.cpuPercentOfOneCore)%)" }) -join ", "
					[Logger]::Logger.Log("  external load: $($externalLoad.externalCpuPercentOfOneCore)% of one core - ABOVE THE $($ExternalLoadAbsoluteCeilingPercent)% ABSOLUTE CEILING ($offenderText) - excluded regardless of this run's own baseline", "Red")
				}
				else {
					[Logger]::Logger.Log("  external load: $($externalLoad.externalCpuPercentOfOneCore)% of one core (provisional - final exclusion is decided once every N in this run has been sampled, against this run's own baseline)", "DarkGray")
				}
				$results.Add($result)
				[Logger]::Logger.Log(("N={0} window {1}: {2}% of one core, total RSS peak {3} MB, {4} webview process(es)" -f `
							$count, $i, $result.cpuPercentOfOneCore, $result.peakTotalRssMb, $result.webviewProcessCount), "Green")
			}
			$report.AddCount($count, $results)
			# Incremental flush: if a later N fails, everything measured so
			# far is still on disk instead of lost with the run.
			$report.Save() | Out-Null
		}
	}
	finally {
		$controller.StopUi()
		$controller.StopAgent()
		$controller.CleanupAgentData()
	}

	# Every N has now been sampled, so this run's own baseline external load
	# exists and every window's provisional (absolute-ceiling-only)
	# contamination flag can be re-judged against it - see
	# [WidgetBudgetReport]::FinalizeExternalLoadExclusions's own doc comment.
	# The medians/measured-status PrintAndBudgetCheck and the final Save()
	# below report are this final decision, not the provisional one the
	# incremental per-N flushes above carried.
	$report.FinalizeExternalLoadExclusions()

	$report.Complete = $true
	$report.PrintAndBudgetCheck()
	$jsonPath = $report.Save()
	[Logger]::Logger.Log("JSON written to $jsonPath", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
	# Flush whatever was measured before the failure - a partial run is
	# still usable instead of losing every completed N.
	if ($report) {
		$partialPath = $report.Save()
		[Logger]::Logger.Log("partial results (up to the failure) written to $partialPath", "Yellow")
	}
	Exit 1
}
finally {
	if ($configWriter) { $configWriter.Restore() }
	if ($trayBackup) { $trayBackup.Restore() }
}

#endregion Script Execution
