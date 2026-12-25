using module '.\PerfCommon.psm1'

<#
.SYNOPSIS
	Measures the CPU and memory each desktop widget window adds to the Arcane
	Uplink UI process, against the per-widget budget (<=80MB private bytes,
	<=1% of one core at a 1s update).

.DESCRIPTION
	The iced app hosts the main window and every widget window in one
	`uplink-ui` process, so a widget's cost is not attributable to a process
	of its own. This script measures by difference instead: for each widget
	count N it seeds `<app config dir>/widgets.json` with exactly N widgets of
	one kind/mode, launches `uplink-ui`, hides the main window to the tray,
	samples the process's CPU, private bytes and working set, and reports
	(total(N) - total(0)) / N as the per-widget cost for every N > 0. The
	main window's own cost is common to every N and cancels out. Private
	bytes is the pass/fail metric against the 80MB budget; working-set RSS
	is reported alongside as information only. The first widget also carries
	one-time costs (the shared data feed, the first window's GPU surface), so
	the per-widget figure is expected to fall as N rises; the marginal cost
	between consecutive counts is printed as well.

	`<app config dir>/widgets.json` and `<app config dir>/tray.json` are
	backed up before the first write and restored afterwards, even on
	failure, so a run never loses a real widget layout or leaves close-to-tray
	enabled. `uplink-ui` is stopped and relaunched once per N so each
	measurement starts from a clean, cold process - never left running when
	the script exits. The script refuses to start while another `uplink-ui`
	is running (the app is single-instance, so a second launch would hand off
	to the running one and measure nothing).

	Each sampling window is checked for unrelated system load:
	[ExternalLoadAnalyzer] diffs a start/end snapshot of every other process
	around each window and excludes a window whose external load departs from
	the run's own median by more than -ExternalLoadDeviationThresholdPercent
	points of one core, or exceeds -ExternalLoadAbsoluteCeilingPercent
	outright. The decision is made once, at the end of the run
	([WidgetBudgetReport]::FinalizeExternalLoadExclusions), because a
	relative rule needs every window before it can judge any one of them;
	`provisionalIsContaminated` in the JSON is the in-run, ceiling-only
	judgment. An N with fewer than two clean windows is reported as **not
	measured**, never as 0 or a pass.

	Hiding the main window uses the app's real close-to-tray path: the script
	writes `closeToTrayEnabled` to tray.json and posts WM_CLOSE to the main
	window (found by its exact title), then requires the window to stay
	hidden after a settle delay ([HideToTrayConfirmation]). With no tray
	icon on the machine the app quits instead and the script fails loudly
	rather than measure a visible window; -AllowVisibleMainWindow measures
	with it visible on purpose.

	Unless -SkipAgent is passed or -Feed is Fallback, the script starts a scratch
	`uplink-agent console` against a freshly stamped data directory (deleted
	afterwards) and stops it afterwards - unless an agent process is already
	running, in which case it is left alone. A scratch agent that does not
	stay up is reported loudly (console and `agentStartFailed` in the JSON),
	never silently treated as "no agent configured".

	Needs a built UI: `cargo build --release -p uplink-app` (or
	`cargo xtask build --release`) produces `target/release/uplink-ui.exe`.

.PARAMETER Kind
	Widget kind id (full, compact-horizontal, compact-vertical, gauges or
	per-core, network-map, memory-grid - `WidgetKind::id` in crates/uplink-app/src/widgets/kind.rs).

	.PARAMETER Mode
	Widget layering mode (window, always-on-top or on-desktop - also accepted
	as alwaysontop / ondesktop, any case; written to widgets.json as
	WidgetMode's camelCase form). on-desktop is Windows only.

.PARAMETER Feed
	Which data route the widgets run on. Agent: widgets are fed by the agent
	through the host router - an agent already running (the installed service,
	or a console agent) is used as is, otherwise a scratch console agent is
	started (debug UI builds only: a release UI accepts only a privileged
	agent, which a plain console agent is not). Fallback: no agent is reached,
	so the in-process collectors feed the widgets. A release UI always finds the
	installed service, so Fallback needs it stopped; a debug UI is pointed at a
	nonexistent endpoint instead. A combination the machine cannot produce is
	refused with the reason, never measured as the other route.

.PARAMETER Counts
	Widget counts to measure. Default 0, 1, 2, 4 (0 is the required
	baseline; every count must be 0-16). Accepts a real PowerShell array
	(`-Counts 0,1,2,4` from `-Command`) or the single comma-separated string
	`-File` hands it; both are parsed the same way by
	[WidgetCountsParser]::Parse.

.PARAMETER WindowSeconds
	Length of each sampling window, once per N. Default 30.

.PARAMETER Repeats
	Sampling windows per N (median + spread). Default 3: a median needs at
	least two clean windows.

.PARAMETER UiExe
	Path to uplink-ui's executable. Defaults to target/release/uplink-ui.exe,
	falling back to target/debug/uplink-ui.exe.

.PARAMETER AgentExe
	Path to uplink-agent's executable, for the auto-started agent (see
	-SkipAgent). Defaults to target/dev-agent/uplink-agent.exe, falling back
	to target/debug then target/release.

.PARAMETER SkipAgent
	Do not start or stop an agent - use whatever is already running (or
	none).

.PARAMETER SettleSeconds
	Wait after launch/hide before sampling starts, so startup is excluded
	from the window. Default 8.

.PARAMETER AllowVisibleMainWindow
	Measure with the main window visible instead of aborting when it cannot
	be hidden to the tray. Every N's totals then include the visible-window
	cost.

.PARAMETER ExternalLoadDeviationThresholdPercent
	A window is excluded when other processes' CPU departs from this run's
	own median external load by more than this many percentage points of one
	logical core. Default 10.0: ordinary background apps on a developer
	desktop hold a steady 15-16% of one core with ~1 point of jitter, while a
	genuine contamination episode adds tens of points. Honest limitation: a
	run that is uniformly busy end to end shows no outlier - see
	-ExternalLoadAbsoluteCeilingPercent.

.PARAMETER ExternalLoadAbsoluteCeilingPercent
	A window is also excluded outright when other processes' CPU exceeds this
	percent of one logical core, for a machine pinned end to end (e.g. by a
	build) where a relative rule sees no outlier. Default 50.0. Also decides
	whether the pre-run warning fires.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind full -Mode window

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind compact-horizontal -Mode always-on-top -Counts 0,1,4 -Repeats 3

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-WidgetPerf.ps1

	Reuses Logger/ScriptControl/MachineState/UiProcessSampler from
	PerfCommon.psm1 via `using module`.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("full", "compact-horizontal", "compact-vertical", "gauges", "per-core", "network-map", "memory-grid")]
	[string]$Kind = "full",

	[Parameter(Mandatory = $false)]
	[ValidateSet("window", "always-on-top", "alwaysontop", "on-desktop", "ondesktop")]
	[string]$Mode = "window",

	[Parameter(Mandatory = $false)]
	[ValidateSet("Agent", "Fallback")]
	[string]$Feed = "Agent",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string[]]$Counts = @("0,1,2,4"),

	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 3600)]
	[int]$WindowSeconds = 30,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 3,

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

	# Writes smoothAnimations=false into every seeded widget (default is on).
	[Parameter(Mandatory = $false)]
	[switch]$NoSmoothAnimations,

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
# Default window sizes match each kind's `min_size` in
# crates/uplink-app/src/widgets/bodies/*.rs, the size a new widget is created
# at. Kind and settings are opaque to the host's config model (see
# crates/uplink-host/src/widgets/config.rs), so they are mirrored here
# deliberately.
class WidgetKindSizes {
	static [hashtable]$Sizes = @{
		"full"               = @{ width = 940; height = 48 }
		"compact-horizontal" = @{ width = 320; height = 64 }
		"compact-vertical"   = @{ width = 140; height = 260 }
		"gauges"             = @{ width = 200; height = 80 }
		"per-core"           = @{ width = 360; height = 80 }
		"network-map"        = @{ width = 360; height = 180 }
		"memory-grid"        = @{ width = 440; height = 240 }
	}
}

# Writes N widgets.json entries of one kind/mode; backup/restore of the
# operator's real file is delegated to [ConfigFileGuard] (PerfCommon.psm1). `WidgetConfig`/`WidgetsFile` shapes match
# crates/uplink-host/src/widgets/config.rs exactly (camelCase, x/y omitted so
# they default to `None` and the OS picks the first position).
class WidgetConfigWriter {
	[string]$Path
	[ConfigFileGuard]$Guard

	WidgetConfigWriter([string]$path) {
		$this.Path = $path
		$this.Guard = [ConfigFileGuard]::new($path)
	}

	static [string] ModeJson([string]$mode) {
		$key = $mode.ToLowerInvariant().Replace("-", "")
		if ($key -eq "window") { return "window" }
		if ($key -eq "alwaysontop") { return "alwaysOnTop" }
		if ($key -eq "ondesktop") { return "onDesktop" }
		throw "unknown widget mode '$mode'"
	}

	[void] Backup() {
		$this.Guard.Backup()
	}

	[void] Restore() {
		$this.Guard.Restore()
	}

	[void] WriteWidgets([string]$kind, [string]$mode, [int]$count) {
		$this.WriteWidgets($kind, $mode, $count, $true)
	}

	[void] WriteWidgets([string]$kind, [string]$mode, [int]$count, [bool]$smooth) {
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
			if (-not $smooth) { $widgets[-1]['smoothAnimations'] = $false }
		}
		$file = [ordered]@{
			version                = 1
			keepOpenWhenMainClosed = $true
			widgets                = @($widgets)
		}
		$json = $file | ConvertTo-Json -Depth 8
		$this.Guard.WriteText($json)
	}
}
# Persists close-to-tray in `<app config dir>/tray.json`
# (crates/uplink-host/src/tray_settings.rs) so the app's real close guard
# hides the main window on WM_CLOSE instead of quitting. Backup/restore is
# delegated to [ConfigFileGuard], so the operator's own preference is never
# changed by a run.
class TraySettingsWriter {
	[string]$Path
	[ConfigFileGuard]$Guard

	TraySettingsWriter([string]$path) {
		$this.Path = $path
		$this.Guard = [ConfigFileGuard]::new($path)
	}

	static [string] EnabledJson() {
		return ([ordered]@{
				version             = 1
				closeToTrayEnabled  = $true
				hiddenAtUpdateExit  = $false
			} | ConvertTo-Json)
	}

	[void] Backup() {
		$this.Guard.Backup()
	}

	[void] Restore() {
		$this.Guard.Restore()
	}

	[void] EnableCloseToTray() {
		$this.Guard.WriteText([TraySettingsWriter]::EnabledJson())
	}
}

# Decides whether this run must refuse to start at all because an uplink-ui
# process is already running. The harness only ever stops the one process it
# itself started, so an already-running instance is not at risk of being
# killed - but it is still not safe to proceed: uplink-ui is single-instance,
# so a second launch hands off to the running one and exits, and the harness
# would measure the wrong process (or none). Pure decision over an
# already-fetched process list, so it is unit-testable without a live
# process - see scripts/perf/tests/InstancePrecondition.Tests.ps1.
class InstancePrecondition {
	# $existingProcesses: whatever `Get-Process -Name
	# ([UiProcessSampler]::HostNames)` already returned (live I/O stays in
	# the caller) - any objects exposing `.Id`. Both $null and an empty list
	# mean "nothing already running".
	static [psobject] Evaluate([array]$existingProcesses) {
		$existing = @($existingProcesses | Where-Object { $_ })
		if ($existing.Count -eq 0) {
			return [pscustomobject]@{ mustAbort = $false; message = $null }
		}
		$ids = ($existing | ForEach-Object { $_.Id }) -join ", "
		$message = "an uplink-ui process is already running (PID(s): $ids) - close it first. " + `
			"This harness only ever stops the uplink-ui process it itself starts (never an unrelated one), and " + `
			"uplink-ui is single-instance - a second launch hands off to the running one - so it refuses to " + `
			"start rather than produce an invalid measurement or contend with your own running app."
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
	# Environment set for the uplink-ui child only (see [UiLauncher]::Launch).
	[hashtable]$UiEnvironment

	WidgetProcessController([string]$uiExe, [string]$agentExe, [bool]$skipAgent, [string]$agentDataDir) {
		$this.UiExe = $uiExe
		$this.AgentExe = $agentExe
		$this.SkipAgent = $skipAgent
		$this.AgentDataDir = $agentDataDir
		$this.AgentLogDir = Join-Path $agentDataDir "logs"
		$this.StartedAgent = $false
		$this.AgentStartFailed = $false
		$this.UiEnvironment = @{}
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
	# itself started) - never every uplink-ui process on the machine by name.
	# Safe to call when nothing is tracked (before the first StartUi, or if
	# StopUi already ran) - a no-op in that case.
	[void] StopUi() {
		if (-not $this.UiProcess) { return }
		Stop-Process -Id $this.UiProcess.Id -Force -ErrorAction SilentlyContinue
		$this.UiProcess.WaitForExit(5000) | Out-Null
		$this.UiProcess = $null
	}

	# Returns the launched Process (from `-PassThru`) so the caller can bind
	# [UiProcessSampler] to this exact PID instead of discovering by name.
	# Also tracked on $this.UiProcess so StopUi knows what it owns.
	[System.Diagnostics.Process] StartUi() {
		$this.UiProcess = [UiLauncher]::Launch($this.UiExe, @(), $this.UiEnvironment)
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
# Collects every N's sampling windows and turns them into per-widget deltas
# against the N=0 baseline. privateMb (the process's own private bytes at the
# end of a window) is the pass/fail metric; rss (peak working set) is carried
# alongside as information only.
class WidgetBudgetReport {
	static [double]$PrivateBudgetMb = 80.0
	static [double]$CpuBudgetPercent = 1.0

	[string]$RepoRoot
	[hashtable]$Machine
	[string]$Kind
	[string]$Mode
	[double]$ExternalLoadDeviationThresholdPercent
	[double]$ExternalLoadAbsoluteCeilingPercent
	[System.Collections.Generic.List[psobject]]$PerCount
	# Set once, on first Save(), so every subsequent incremental flush
	# overwrites the same file instead of scattering one per AddCount call.
	[string]$SavedPath
	# Flipped to $true by the caller only once the whole run finishes
	# successfully - Save() records this as `partial` in the JSON so a run
	# that failed mid-way is visibly incomplete.
	[bool]$Complete
	# Flipped to $true by FinalizeExternalLoadExclusions once every window's
	# contamination flag has been re-judged against the run's own baseline -
	# Save() records this so a reader can tell whether each window's
	# `isContaminated` is the final decision or only the provisional,
	# absolute-ceiling-only one made as the window was captured.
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

	# A window whose `externalLoad.isContaminated` flag is set had unrelated
	# system load during it, so it is dropped from every median. The flag
	# reflects whichever judgment has run so far (provisional, or final once
	# FinalizeExternalLoadExclusions has run); AddCount is called with the
	# same `$results` both times. With fewer than 2 clean windows left, this N
	# is recorded as **not measured**: `measured = $false` and every median
	# `$null` - never a number, never a pass.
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
		$privateValues = @($clean | ForEach-Object { $_.privateMb } | Where-Object { $null -ne $_ })
		$private = if ($privateValues.Count -gt 0) { [WidgetBudgetReport]::Median([double[]]$privateValues) } else { $null }
		$rss = [WidgetBudgetReport]::Median([double[]]($clean | ForEach-Object { $_.peakRssMb }))

		$this.PerCount.Add([pscustomobject]@{
				count            = $count
				measured         = $true
				cpuMedian        = $cpu
				privateMedian    = $private
				rssMedian        = $rss
				cleanWindowCount = $clean.Count
				dirtyWindowCount = $dirty.Count
				results          = $results
			})
	}

	# Re-judges every captured window's contamination flag against this run's
	# own baseline, once every N has been sampled and every window's raw
	# external load is known - a relative rule cannot judge any one window
	# before it has seen them all. `provisionalIsContaminated` (set once as
	# each window was captured) is left untouched so the JSON always says
	# which judgment is which. Every count's summary is then rebuilt from
	# scratch via AddCount, since those were computed from the provisional
	# flags.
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

	[psobject] Baseline() {
		return $this.PerCount | Where-Object { $_.count -eq 0 -and $_.measured -ne $false } | Select-Object -First 1
	}

	# Per-widget cost for every measured N > 0, derived from the `$perCount`
	# list AddCount builds (pure, so it is testable without a live process).
	# Each entry carries:
	#   - perWidget*: (total(N) - total(0)) / N, the figure checked against the
	#     budget. It includes the first widget's one-time costs, so it
	#     overstates the steady cost at low N.
	#   - marginal*: (total(N) - total(prev)) / (N - prev) against the nearest
	#     lower *measured* count - the steady cost of one more widget, printed
	#     for information.
	#   - cpuPass/privatePass: $true/$false against the budget, $null when the
	#     number is unknown (never reads as a pass).
	# Returns @() if there is no measured N=0 baseline.
	static [array] DeltaEntries([array]$perCount) {
		$measured = @($perCount | Where-Object { $_.measured -ne $false })
		$baseline = @($measured | Where-Object { $_.count -eq 0 }) | Select-Object -First 1
		if (-not $baseline) { return @() }
		$sorted = @($measured | Where-Object { $_.count -gt 0 } | Sort-Object count)
		$entries = @()
		$prev = $baseline
		foreach ($entry in $sorted) {
			$added = $entry.count - $prev.count
			$privateKnown = ($null -ne $entry.privateMedian) -and ($null -ne $baseline.privateMedian)
			$marginalPrivateKnown = ($null -ne $entry.privateMedian) -and ($null -ne $prev.privateMedian)
			$perWidgetCpu = [math]::Round(($entry.cpuMedian - $baseline.cpuMedian) / $entry.count, 3)
			$perWidgetPrivate = if ($privateKnown) { [math]::Round(($entry.privateMedian - $baseline.privateMedian) / $entry.count, 1) } else { $null }
			$entries += [pscustomobject]@{
				count                = $entry.count
				prevCount            = $prev.count
				addedWidgets         = $added
				perWidgetCpu         = $perWidgetCpu
				perWidgetPrivateMb   = $perWidgetPrivate
				perWidgetRssMb       = [math]::Round(($entry.rssMedian - $baseline.rssMedian) / $entry.count, 1)
				marginalCpu          = [math]::Round(($entry.cpuMedian - $prev.cpuMedian) / $added, 3)
				marginalPrivateMb    = if ($marginalPrivateKnown) { [math]::Round(($entry.privateMedian - $prev.privateMedian) / $added, 1) } else { $null }
				marginalRssMb        = [math]::Round(($entry.rssMedian - $prev.rssMedian) / $added, 1)
				cpuPass              = ($perWidgetCpu -le [WidgetBudgetReport]::CpuBudgetPercent)
				privatePass          = if ($null -ne $perWidgetPrivate) { $perWidgetPrivate -le [WidgetBudgetReport]::PrivateBudgetMb } else { $null }
			}
			$prev = $entry
		}
		return $entries
	}

	# "FAIL" if any measured N exceeds either budget, "UNKNOWN" if none fails
	# but some number is unknown, "PASS" only when every measured N passes
	# both, "NOT MEASURED" when there is nothing to judge.
	static [string] Verdict([array]$entries) {
		if (-not $entries -or $entries.Count -eq 0) { return "NOT MEASURED" }
		$failed = @($entries | Where-Object { $_.cpuPass -eq $false -or $_.privatePass -eq $false })
		if ($failed.Count -gt 0) { return "FAIL" }
		$unknown = @($entries | Where-Object { $null -eq $_.privatePass })
		if ($unknown.Count -gt 0) { return "UNKNOWN" }
		return "PASS"
	}

	static [string] PassText($pass) {
		if ($null -eq $pass) { return "unknown" }
		if ($pass) { return "PASS" }
		return "FAIL"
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

		$entries = [WidgetBudgetReport]::DeltaEntries($this.PerCount)
		foreach ($e in $entries) {
			$privateText = if ($null -ne $e.perWidgetPrivateMb) { "$($e.perWidgetPrivateMb) MB private/widget ($([WidgetBudgetReport]::PassText($e.privatePass)), budget <=$([WidgetBudgetReport]::PrivateBudgetMb)MB)" } else { "private bytes unknown" }
			[Logger]::Logger.Log(
				("N={0}: vs N=0 -> {1}% CPU/widget ({2}, budget <={3}%), {4}, {5} MB working set/widget (info)" -f `
						$e.count, $e.perWidgetCpu, [WidgetBudgetReport]::PassText($e.cpuPass), [WidgetBudgetReport]::CpuBudgetPercent, $privateText, $e.perWidgetRssMb),
				"Green")
			$marginalPrivateText = if ($null -ne $e.marginalPrivateMb) { "$($e.marginalPrivateMb) MB" } else { "unknown" }
			[Logger]::Logger.Log(
				("  marginal vs N={0} (+{1} widget(s)): {2}% CPU, {3} private, {4} MB working set per added widget (info)" -f `
						$e.prevCount, $e.addedWidgets, $e.marginalCpu, $marginalPrivateText, $e.marginalRssMb),
				"DarkGray")
		}
		$verdict = [WidgetBudgetReport]::Verdict($entries)
		$color = if ($verdict -eq "PASS") { "Green" } elseif ($verdict -eq "FAIL") { "Red" } else { "Yellow" }
		[Logger]::Logger.LogDisplay("Per-widget budget verdict: $verdict", $color)
	}

	# Writes (or overwrites) one JSON file for this run. The path is chosen
	# once, on the first call, and cached in $this.SavedPath so every later
	# call - including the incremental flush after each N's AddCount and any
	# on-failure flush from the script's top-level catch - lands on the same
	# file. `partial: true` unless the caller has set `$this.Complete = $true`.
	[string] Save() {
		if (-not $this.SavedPath) {
			$outDir = Join-Path $this.RepoRoot "target\perf\results"
			New-Item -ItemType Directory -Force -Path $outDir | Out-Null
			$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
			$this.SavedPath = Join-Path $outDir "widget-perf-$($this.Machine.feed)-$($this.Kind)-$($this.Mode)-$stamp.json"
		}
		@{
			machine                               = $this.Machine
			kind                                  = $this.Kind
			mode                                  = $this.Mode
			externalLoadDeviationThresholdPercent = $this.ExternalLoadDeviationThresholdPercent
			externalLoadAbsoluteCeilingPercent    = $this.ExternalLoadAbsoluteCeilingPercent
			externalLoadFinalized                 = $this.ExternalLoadFinalized
			partial                               = (-not $this.Complete)
			perCount                              = $this.PerCount
		} | ConvertTo-Json -Depth 12 | Set-Content -Path $this.SavedPath -Encoding UTF8
		return $this.SavedPath
	}
}

# Decides whether the requested -Feed can be produced on this machine and how:
# whether a scratch agent must be started and whether a debug UI must be
# pointed away from the installed service. Pure decision over already-fetched
# facts, so it is unit-testable without a live service or process - see
# scripts/perf/tests/WidgetFeedPlan.Tests.ps1.
#
# A release UI always connects to the platform-default endpoint and accepts
# only a privileged agent, so on a machine with the service installed and
# running it cannot be made to use the fallback route, and a plain scratch
# console agent is refused by it. A debug UI honours ARCANE_UPLINK_ENDPOINT
# (crates/uplink-host/src/ipc/client.rs), which makes both routes reachable.
class WidgetFeedPlan {
	static [string] UnreachableEndpoint() {
		return "\.\pipe\arcane-uplink-perf-nofeed-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
	}

	# $agentRunning: the service or any uplink-agent process is already up.
	# $scratchAgentAllowed: false under -SkipAgent.
	static [psobject] Evaluate([string]$feed, [bool]$debugBuild, [bool]$agentRunning, [bool]$scratchAgentAllowed) {
		$plan = [pscustomobject]@{ canRun = $true; reason = $null; startScratchAgent = $false; endpointOverride = $null }
		if ($feed -eq "Agent") {
			if ($agentRunning) { return $plan }
			if (-not $scratchAgentAllowed) {
				$plan.canRun = $false
				$plan.reason = "-Feed Agent needs an agent but none is running and -SkipAgent forbids starting one"
			}
			elseif (-not $debugBuild) {
				$plan.canRun = $false
				$plan.reason = "-Feed Agent needs a privileged agent for a release UI (the installed service, or an elevated uplink-agent console --privileged) and none is running; a scratch console agent is refused by a release UI, so the run would silently measure the fallback route"
			}
			else {
				$plan.startScratchAgent = $true
			}
			return $plan
		}
		if ($feed -eq "Fallback") {
			if ($debugBuild) {
				$plan.endpointOverride = [WidgetFeedPlan]::UnreachableEndpoint()
			}
			elseif ($agentRunning) {
				$plan.canRun = $false
				$plan.reason = "-Feed Fallback cannot be produced: an agent is running and a release UI always reaches the platform-default endpoint. Stop the agent (the ArcaneUplinkAgent service needs elevation) or use a debug UI build, which honours ARCANE_UPLINK_ENDPOINT"
			}
			return $plan
		}
		throw "unknown feed '$feed'"
	}
}

# Reports which data route the run is expected to exercise, so a number
# measured with no agent is never mistaken for one measured against one.
class WidgetRunPreflight {
	static [string]$AgentServiceName = "ArcaneUplinkAgent"

	# "service-agent" (the installed service), "console-agent" (an
	# `uplink-agent console` process, scratch or the developer's own) or
	# "fallback" (no agent: the app serves pillars from in-process
	# collectors, which changes what is being measured).
	static [string] FeedRoute([bool]$serviceRunning, [bool]$agentProcessRunning) {
		if ($serviceRunning) { return "service-agent" }
		if ($agentProcessRunning) { return "console-agent" }
		return "fallback"
	}
}

# Decides whether one "window found, IsWindowVisible false" observation is
# confirmed proof the main window was hidden to the tray (WM_CLOSE handled by
# the app's close-to-tray handling), or is instead the same transient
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

# Titles of the app's windows (crates/uplink-app/src/shell/app.rs): the main
# window is "Arcane Uplink", each widget window "Arcane Uplink widget", so
# the main window must be matched exactly.
$script:MainWindowTitle = "Arcane Uplink"

$script:WM_CLOSE = 0x0010

# How long a "window found, not visible" candidate must keep holding after
# it is first observed before [HideToTrayConfirmation] trusts it (see that
# class's own doc comment for why the raw observation alone is not proof).
# 750ms is comfortably longer than DestroyWindow's own hide-then-destroy
# sequence (which completes on the UI thread with no I/O in between) while
# adding only one extra beat to the existing 300ms poll cadence below.
$script:HideConfirmationSettleMs = 750

# Posts WM_CLOSE to the main window so the app's close guard
# (crates/uplink-app/src/shell/startup.rs `on_close_requested`) hides it
# instead of quitting. Found by exact title, not by Process.MainWindowHandle:
# that returns the first visible unowned window in Z-order, which is a widget
# window as soon as one is open. The main window is created hidden and
# revealed once startup has decided to show it, so the close is only sent
# once it is visible - a close sent earlier could be undone by that reveal.
# Returns $true once the window is confirmed hidden - see
# [HideToTrayConfirmation] for what "confirmed" requires beyond the raw
# "still present, IsWindowVisible false" observation; $false if the main
# window never appeared or no candidate observation was confirmed within
# $TimeoutSeconds. Fails the whole script loudly - not just this function -
# if the process exits instead of staying hidden: that means no tray icon
# exists on this machine (the close guard then exits the app), which would
# otherwise make every subsequent N silently measure a freshly relaunched,
# never-hidden window.
function Close-ArcaneUplinkWindowToTray([int]$ProcessId, [int]$TimeoutSeconds) {
	Register-ArcaneUplinkPerfNative
	$deadline = (Get-Date).AddSeconds($TimeoutSeconds)

	$main = $null
	while ((Get-Date) -lt $deadline) {
		$main = [ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
			Where-Object { $_.Title -ceq $script:MainWindowTitle } |
			Select-Object -First 1
		if ($main -and $main.Visible) { break }
		$main = $null
		Start-Sleep -Milliseconds 500
	}
	if (-not $main) { return $false }

	[ArcaneUplinkPerf.TopLevelWindows]::PostMessage($main.Handle, $script:WM_CLOSE, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null

	while ((Get-Date) -lt $deadline) {
		if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
			[ScriptControl]::StopOnFailure("uplink-ui (PID $ProcessId) exited after WM_CLOSE instead of hiding to the tray - there is no tray icon on this machine, or tray.json was not read (see crates/uplink-app/src/shell/startup.rs on_close_requested)")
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
				[ScriptControl]::StopOnFailure("uplink-ui (PID $ProcessId) exited while this script was confirming it had hidden to the tray - there is no tray icon on this machine, or tray.json was not read (see crates/uplink-app/src/shell/startup.rs on_close_requested)")
			}
			[Logger]::Logger.Log("hide-to-tray candidate not confirmed ($($confirmation.reason)) - continuing to poll rather than trust a single observation", "Yellow")
		}
		Start-Sleep -Milliseconds 300
	}
	return $false
}

# Titles and visibility of the app's top-level windows, recorded with each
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
	# genuinely heavy before waiting minutes to find out it cost a window.
	# A short two-second start/end diff of every process, reusing the same
	# [ExternalLoadAnalyzer] the real sampling windows use, checked only
	# against -ExternalLoadAbsoluteCeilingPercent (there is no run yet to have
	# a baseline). Honest limitation: this cannot see a heavy load that starts
	# only after this probe, and a machine that stays uniformly loaded for the
	# whole run looks unremarkable to the run's own relative check.
	[Logger]::Logger.Log("checking for processes already burning CPU before this run starts...", "DarkGray")
	$preflightStart = [ExternalProcessSampler]::CaptureAll()
	Start-Sleep -Seconds 2
	$preflightEnd = [ExternalProcessSampler]::CaptureAll()
	$preflightRows = [ExternalLoadAnalyzer]::Diff($preflightStart, $preflightEnd, @($PID))
	$preflightEval = [ExternalLoadAnalyzer]::Evaluate($preflightRows, 2.0)
	if ($preflightEval.externalCpuPercentOfOneCore -gt $ExternalLoadAbsoluteCeilingPercent) {
		$preflightOffenders = ($preflightEval.offendingProcesses | ForEach-Object { "$($_.name) ($($_.cpuPercentOfOneCore)%)" }) -join ", "
		[Logger]::Logger.LogDisplay(
			"WARNING: something is burning a lot of CPU right now - $($preflightEval.externalCpuPercentOfOneCore)% of one core ($preflightOffenders), above the $($ExternalLoadAbsoluteCeilingPercent)% absolute ceiling. A normal desktop's idle background apps are fine; this only fires on genuinely heavy load (e.g. a build compiling). Consider waiting for it to finish before starting a long run.",
			"Yellow")
	}

	# Validated first, before touching a single process: a bad -Counts value
	# (out of range, non-numeric, no 0 baseline) must never launch anything.
	$parsedCounts = [WidgetCountsParser]::Parse($Counts)

	# Refuse to start at all while an uplink-ui process is already running -
	# checked before touching a single process. See [InstancePrecondition].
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
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: cargo build --release -p uplink-app (or cargo xtask build --release)")
	}
	if ($UiExe -match "\\debug\\") {
		[Logger]::Logger.Log("measuring a debug build - not representative of a release build's cost", "Yellow")
	}

	$serviceRunning = [bool](Get-Service -Name ([WidgetRunPreflight]::AgentServiceName) -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq "Running" })
	$agentRunning = $serviceRunning -or [bool](Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue)
	$plan = [WidgetFeedPlan]::Evaluate($Feed, [bool]($UiExe -match "\\debug\\"), $agentRunning, (-not [bool]$SkipAgent))
	if (-not $plan.canRun) {
		[ScriptControl]::StopOnFailure($plan.reason)
	}

	if ($plan.startScratchAgent -and -not $AgentExe) {
		foreach ($candidate in @("target\dev-agent\uplink-agent.exe", "target\debug\uplink-agent.exe", "target\release\uplink-agent.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $AgentExe = $full; break }
		}
	}
	if ($plan.startScratchAgent -and (-not $AgentExe -or -not (Test-Path $AgentExe))) {
		[ScriptControl]::StopOnFailure("uplink-agent not found and none is running. Build it first (cargo xtask agent, or cargo build -p uplink-agent)")
	}

	$machine = [MachineState]::Capture()
	$machine.allowVisibleMainWindow = [bool]$AllowVisibleMainWindow
	$machine.smoothAnimations = (-not $NoSmoothAnimations)
	$machine.icedBackend = [string]$env:ICED_BACKEND
	$machine.agentStartFailed = $false
	$machine.agentStartFailureReason = $null
	$machine.feedRoute = $null
	$machine.feed = $Feed
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores", "DarkGray")
	[Logger]::Logger.Log("feed=$Feed kind=$Kind mode=$Mode counts=$($parsedCounts -join ',') UiExe=$UiExe", "DarkGray")

	$identifier = [UiProcessSampler]::Identifier
	$appConfigDir = Join-Path $env:APPDATA $identifier
	$widgetsJsonPath = Join-Path $appConfigDir "widgets.json"
	$trayJsonPath = Join-Path $appConfigDir "tray.json"
	[Logger]::Logger.Log("widgets config: $widgetsJsonPath", "DarkGray")
	[Logger]::Logger.Log("tray settings: $trayJsonPath", "DarkGray")

	$configWriter = [WidgetConfigWriter]::new($widgetsJsonPath)
	$configWriter.Backup()
	$trayWriter = [TraySettingsWriter]::new($trayJsonPath)
	$trayWriter.Backup()

	# Freshly stamped every run - never a fixed, reused path - so a
	# differently-versioned uplink-agent build never reopens another build's
	# database (see [WidgetProcessController]::EnsureAgent's own doc
	# comment). Deleted again by CleanupAgentData() once this run is done.
	$agentDataDir = Join-Path $repoRoot "target\perf\widget-agent-data-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
	$controller = [WidgetProcessController]::new($UiExe, $AgentExe, (-not $plan.startScratchAgent), $agentDataDir)
	if ($plan.endpointOverride) {
		$controller.UiEnvironment["ARCANE_UPLINK_ENDPOINT"] = $plan.endpointOverride
	}

	$report = [WidgetBudgetReport]::new($repoRoot, $machine, $Kind, $Mode, $ExternalLoadDeviationThresholdPercent, $ExternalLoadAbsoluteCeilingPercent)

	try {
		$controller.EnsureAgent()
		$machine.agentStartFailed = $controller.AgentStartFailed
		$machine.agentStartFailureReason = $controller.AgentStartFailureReason

		$serviceRunning = [bool](Get-Service -Name ([WidgetRunPreflight]::AgentServiceName) -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq "Running" })
		$agentRunning = [bool](Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue)
		$machine.feedRoute = if ($plan.endpointOverride) { "fallback" } else { [WidgetRunPreflight]::FeedRoute($serviceRunning, $agentRunning) }
		$machine.endpointOverride = $plan.endpointOverride
		$routeIsAgent = ($machine.feedRoute -ne "fallback")
		if (($Feed -eq "Agent") -ne $routeIsAgent) {
			[ScriptControl]::StopOnFailure("-Feed $Feed was requested but the run would measure the $($machine.feedRoute) route (scratch agent failed to start: $($machine.agentStartFailed)) - refusing to record it under the wrong feed")
		}
		if ($machine.feedRoute -eq "fallback") {
			[Logger]::Logger.Log("no agent is reached: the app serves pillars from in-process collectors", "Yellow")
		}

		foreach ($count in $parsedCounts) {
			[Logger]::Logger.Log("--- N=$count ---", "Cyan")
			$controller.StopUi()
			$configWriter.WriteWidgets($Kind, $Mode, $count, (-not $NoSmoothAnimations))
			$trayWriter.EnableCloseToTray()
			$launchedProcess = $controller.StartUi()

			# Bind to the exact process this script just launched - never
			# discover by name. The 30s window is not "wait for it to appear"
			# (StartUi's -PassThru already gives the PID immediately) but
			# "give a launch failure or an immediate single-instance exit
			# time to show up".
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
					[ScriptControl]::StopOnFailure("could not hide the main window to the tray within 30s (N=$count) - aborting instead of silently measuring it visible. Pass -AllowVisibleMainWindow to measure with it visible anyway")
				}
				[Logger]::Logger.Log("could not hide the main window to the tray within 30s (N=$count) - -AllowVisibleMainWindow was passed, so measuring with it visible as requested", "Yellow")
			}

			Start-Sleep -Seconds $SettleSeconds

			$results = New-Object System.Collections.Generic.List[psobject]
			for ($i = 1; $i -le $Repeats; $i++) {
				[Logger]::Logger.Log("N=$count window $i/$Repeats (${WindowSeconds}s)", "DarkGray")
				$externalStart = [ExternalProcessSampler]::CaptureAll()
				$result = $sampler.SampleWindow($WindowSeconds)
				if ($null -eq $result) {
					# Distinguishes "the host exited" (with its exit code, if
					# obtainable) from "sampling itself threw". See
					# [SampleFailureClassifier].
					$cause = if ($sampler.LastFailure) { $sampler.LastFailure.message } else { "unknown - SampleWindow returned `$null without recording why (this is a bug in SampleWindow itself, please report it)" }
					[ScriptControl]::StopOnFailure("sampling window $i failed for N=$count - $cause")
				}
				$externalEnd = [ExternalProcessSampler]::CaptureAll()

				# The app's own process and this script's own PowerShell
				# process never count as "external" load.
				$excludePids = @($sampler.HostProcessId, $PID)
				$externalDiffRows = [ExternalLoadAnalyzer]::Diff($externalStart, $externalEnd, $excludePids)
				$externalLoad = [ExternalLoadAnalyzer]::Evaluate($externalDiffRows, $result.wallSeconds)
				# Provisional contamination decision only: this run's own
				# baseline does not exist yet (it needs every window in the
				# run - see [WidgetBudgetReport]::FinalizeExternalLoadExclusions,
				# called once every N has been sampled), so only the absolute
				# safety net applies here. `provisionalIsContaminated` is set
				# once and never touched again; the final judgment overwrites
				# `isContaminated` in place.
				$provisionalIsContaminated = ($externalLoad.externalCpuPercentOfOneCore -gt $ExternalLoadAbsoluteCeilingPercent)
				$externalLoad | Add-Member -NotePropertyName provisionalIsContaminated -NotePropertyValue $provisionalIsContaminated
				$externalLoad | Add-Member -NotePropertyName isContaminated -NotePropertyValue $provisionalIsContaminated
				$externalLoad | Add-Member -NotePropertyName baselineExternalCpuPercentOfOneCore -NotePropertyValue $null
				$externalLoad | Add-Member -NotePropertyName deviationFromBaselinePercent -NotePropertyValue $null

				$result | Add-Member -NotePropertyName windows -NotePropertyValue (Get-ArcaneUplinkWindows $sampler.HostProcessId)
				$result | Add-Member -NotePropertyName externalLoad -NotePropertyValue $externalLoad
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
				[Logger]::Logger.Log(("N={0} window {1}: {2}% of one core, {3} MB private, {4} MB working set peak" -f `
							$count, $i, $result.cpuPercentOfOneCore, $result.privateMb, $result.peakRssMb), "Green")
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
	# exists and every window's provisional contamination flag can be
	# re-judged against it. The medians PrintAndBudgetCheck and the final
	# Save() report are this final decision.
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
	foreach ($writer in @($configWriter, $trayWriter)) {
		if (-not $writer) { continue }
		$writer.Restore()
		$name = Split-Path -Leaf $writer.Path
		[Logger]::Logger.Log("$name restored byte-identically: $($writer.Guard.MatchesOriginal()) (sha256 before $($writer.Guard.HashBefore), after $([ConfigFileGuard]::Hash($writer.Path)))", "DarkGray")
	}
}

#endregion Script Execution
