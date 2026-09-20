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
	real widget layout. The UI process (and its WebView2 children) is
	stopped and restarted once per N so each measurement starts from a
	clean, cold process tree - never left running when the script exits.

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
	against a scratch data directory, and stops it afterwards - unless an
	agent process is already running, in which case it is left alone
	(assumed to be the developer's own).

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
	[switch]$AllowVisibleMainWindow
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

# Writes N widgets.json entries of one kind/mode and restores the operator's
# real file afterwards. `WidgetConfig`/`WidgetsFile` shapes match
# ui/src-tauri/src/widgets/config.rs exactly (camelCase, x/y omitted so they
# default to `None` and the OS picks the first position).
class WidgetConfigWriter {
	[string]$Path
	[string]$BackupPath
	[bool]$HadOriginal

	WidgetConfigWriter([string]$path) {
		$this.Path = $path
		$this.BackupPath = "$path.perf-backup"
		$this.HadOriginal = $false
	}

	static [string] ModeJson([string]$mode) {
		if ($mode -eq "window") { return "window" }
		if ($mode -eq "always-on-top") { return "alwaysOnTop" }
		if ($mode -eq "on-desktop") { return "onDesktop" }
		throw "unknown widget mode '$mode'"
	}

	[void] Backup() {
		if (Test-Path $this.Path) {
			$this.HadOriginal = $true
			Copy-Item -Path $this.Path -Destination $this.BackupPath -Force
			[Logger]::Logger.Log("backed up existing widgets.json to $($this.BackupPath)", "DarkGray")
		}
		else {
			$this.HadOriginal = $false
		}
	}

	[void] Restore() {
		$dir = Split-Path -Parent $this.Path
		if ($this.HadOriginal) {
			Copy-Item -Path $this.BackupPath -Destination $this.Path -Force
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
			[Logger]::Logger.Log("restored the original widgets.json", "DarkGray")
		}
		elseif (Test-Path $this.Path) {
			Remove-Item -Path $this.Path -Force -ErrorAction SilentlyContinue
			[Logger]::Logger.Log("removed the widgets.json this run created (none existed before)", "DarkGray")
		}
		if ((Test-Path $this.BackupPath)) {
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
		}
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

# Starts/stops the UI process tree and (unless -SkipAgent) a scratch agent,
# so every N in -Counts measures a fresh, cold process tree.
class WidgetProcessController {
	[string]$UiExe
	[string]$AgentExe
	[bool]$SkipAgent
	[bool]$StartedAgent
	[System.Diagnostics.Process]$AgentProcess
	[string]$AgentDataDir

	WidgetProcessController([string]$uiExe, [string]$agentExe, [bool]$skipAgent, [string]$agentDataDir) {
		$this.UiExe = $uiExe
		$this.AgentExe = $agentExe
		$this.SkipAgent = $skipAgent
		$this.AgentDataDir = $agentDataDir
		$this.StartedAgent = $false
	}

	[void] EnsureAgent() {
		if ($this.SkipAgent) { return }
		$existing = Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue
		if ($existing) {
			[Logger]::Logger.Log("an uplink-agent is already running (PID $($existing[0].Id)) - leaving it alone", "DarkGray")
			return
		}
		New-Item -ItemType Directory -Force -Path $this.AgentDataDir | Out-Null
		[Logger]::Logger.Log("starting scratch agent: $($this.AgentExe) console --data-dir $($this.AgentDataDir)", "DarkGray")
		$this.AgentProcess = Start-Process -FilePath $this.AgentExe `
			-ArgumentList @("console", "--data-dir", $this.AgentDataDir) `
			-WindowStyle Hidden -PassThru
		$this.StartedAgent = $true
		Start-Sleep -Seconds 3
	}

	[void] StopAgent() {
		if (-not $this.StartedAgent -or -not $this.AgentProcess) { return }
		Stop-Process -Id $this.AgentProcess.Id -Force -ErrorAction SilentlyContinue
		$this.AgentProcess.WaitForExit(5000) | Out-Null
	}

	[void] StopUi() {
		$targets = @(Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue)
		$idFilter = [UiProcessSampler]::Identifier
		$webviews = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
			Where-Object { $_.CommandLine -like "*$idFilter*" })
		foreach ($p in $targets) {
			Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
		}
		foreach ($p in $webviews) {
			Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
		}
		if ($targets.Count -gt 0 -or $webviews.Count -gt 0) {
			Start-Sleep -Seconds 2
		}
	}

	[void] StartUi() {
		# Read by WebView2 on process start (Start-Process's child inherits
		# the calling process's environment block) - opens the CDP port
		# [WebViewDevTools] uses to enable close-to-tray on the main window
		# before it is closed to the tray.
		$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = [WebViewDevTools]::BrowserArguments()
		Start-Process -FilePath $this.UiExe | Out-Null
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
	[System.Collections.Generic.List[psobject]]$PerCount

	WidgetBudgetReport([string]$repoRoot, [hashtable]$machine, [string]$kind, [string]$mode) {
		$this.RepoRoot = $repoRoot
		$this.Machine = $machine
		$this.Kind = $kind
		$this.Mode = $mode
		$this.PerCount = New-Object System.Collections.Generic.List[psobject]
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

	[void] AddCount([int]$count, [System.Collections.Generic.List[psobject]]$results) {
		$cpu = [WidgetBudgetReport]::Median([double[]]($results | ForEach-Object { $_.cpuPercentOfOneCore }))
		# Not a plain [double[]] cast: $null (unknown private bytes) silently
		# converts to 0 under that cast, which is exactly the "unknown reads
		# as a pass" bug this guards against - so unknown windows are dropped
		# before Median runs, and $private stays $null when none remain.
		$privateValues = @($results | ForEach-Object { [WidgetBudgetReport]::TotalPrivateMb($_.processes) } | Where-Object { $null -ne $_ })
		$private = if ($privateValues.Count -gt 0) { [WidgetBudgetReport]::Median([double[]]$privateValues) } else { $null }
		$rss = [WidgetBudgetReport]::Median([double[]]($results | ForEach-Object { $_.peakTotalRssMb }))
		$this.PerCount.Add([pscustomobject]@{
				count         = $count
				cpuMedian     = $cpu
				privateMedian = $private
				rssMedian     = $rss
				results       = $results
			})
	}

	[psobject] Baseline() {
		return $this.PerCount | Where-Object { $_.count -eq 0 } | Select-Object -First 1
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
		$baseline = @($perCount | Where-Object { $_.count -eq 0 }) | Select-Object -First 1
		if (-not $baseline) { return @() }
		$sorted = @($perCount | Where-Object { $_.count -gt 0 } | Sort-Object count)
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
		if (-not $baseline) {
			[Logger]::Logger.Log("no N=0 baseline was measured - cannot compute a per-widget delta", "Yellow")
			return
		}
		$baselinePrivateText = if ($null -eq $baseline.privateMedian) { "unknown (no private-bytes data)" } else { "$($baseline.privateMedian) MB" }
		[Logger]::Logger.Log(
			"N=0 baseline: $($baseline.cpuMedian)% of one core, $baselinePrivateText private bytes, $($baseline.rssMedian) MB working set (info)",
			"DarkGray")

		$marginals = [WidgetBudgetReport]::MarginalEntries($this.PerCount)
		foreach ($entry in ($this.PerCount | Where-Object { $_.count -gt 0 } | Sort-Object count)) {
			$marginal = $marginals | Where-Object { $_.count -eq $entry.count } | Select-Object -First 1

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
				# A clean per-widget number: both totals in the subtraction
				# already include one full copy of the shared feed, so this
				# is the marginal cost of one more widget - the budgeted
				# metric per the user's decision - checked directly.
				$cpuPass = if ($marginal.cpuMarginal -le 1) { "PASS" } else { "FAIL" }
				if ($null -ne $marginal.privateMarginal) {
					$privatePass = if ($marginal.privateMarginal -le 80) { "PASS" } else { "FAIL" }
					$privateSummary = "$($marginal.privateMarginal) MB private/widget ($privatePass, budget <=80MB)"
				}
				else {
					$privateSummary = "unknown (no private-bytes data)"
				}
				[Logger]::Logger.Log(
					("N={0}: marginal vs N={1} (+{2} widget(s)) -> {3}% CPU/widget ({4}, budget <=1%), {5}, {6} MB working set/widget (info); old division (info only): {7}% CPU, {8} private, {9} MB working set" -f `
							$entry.count, $marginal.prevCount, $marginal.addedWidgets, $marginal.cpuMarginal, $cpuPass, $privateSummary, $marginal.rssMarginal, `
							$cpuDivision, $privateDivisionText, $rssDivision),
					"Green")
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

	[string] Save() {
		$outDir = Join-Path $this.RepoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $outDir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$path = Join-Path $outDir "widget-perf-$($this.Kind)-$($this.Mode)-$stamp.json"
		@{
			machine  = $this.Machine
			kind     = $this.Kind
			mode     = $this.Mode
			perCount = $this.PerCount
		} | ConvertTo-Json -Depth 10 | Set-Content -Path $path -Encoding UTF8
		return $path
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

# Enables close-to-tray over CDP ([WebViewDevTools]) and posts WM_CLOSE to
# the main window so `ui/src-tauri/src/tray.rs`'s close guard hides it
# instead of quitting the app. Returns $true once the window is confirmed
# hidden (still present, IsWindowVisible false); $false if the main window
# was never found or close-to-tray could not be enabled within
# $TimeoutSeconds (the caller measures with the window as-is in that case).
# Fails the whole script loudly - not just this function - if the process
# exits after WM_CLOSE instead of hiding: that means close-to-tray reported
# enabled but the guard did not actually fire, which would otherwise make
# every subsequent N in this run silently measure a freshly relaunched
# (never-hidden) window.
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
		if ($stillMain -and -not $stillMain.Visible) { return $true }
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
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores", "DarkGray")
	[Logger]::Logger.Log("kind=$Kind mode=$Mode counts=$($parsedCounts -join ',') UiExe=$UiExe", "DarkGray")

	$identifier = [UiProcessSampler]::Identifier
	$appConfigDir = Join-Path $env:APPDATA $identifier
	$widgetsJsonPath = Join-Path $appConfigDir "widgets.json"
	[Logger]::Logger.Log("widgets config: $widgetsJsonPath", "DarkGray")

	$configWriter = [WidgetConfigWriter]::new($widgetsJsonPath)
	$configWriter.Backup()

	$agentDataDir = Join-Path $repoRoot "target\perf\widget-agent-data"
	$controller = [WidgetProcessController]::new($UiExe, $AgentExe, [bool]$SkipAgent, $agentDataDir)

	$report = [WidgetBudgetReport]::new($repoRoot, $machine, $Kind, $Mode)

	try {
		$controller.EnsureAgent()

		foreach ($count in $parsedCounts) {
			[Logger]::Logger.Log("--- N=$count ---", "Cyan")
			$controller.StopUi()
			$configWriter.WriteWidgets($Kind, $Mode, $count)
			$controller.StartUi()

			$sampler = [UiProcessSampler]::new()
			$discovered = $false
			$deadline = (Get-Date).AddSeconds(30)
			while ((Get-Date) -lt $deadline) {
				if ($sampler.Discover()) { $discovered = $true; break }
				Start-Sleep -Milliseconds 500
			}
			if (-not $discovered) {
				[ScriptControl]::StopOnFailure("uplink-ui did not appear within 30s after launch (N=$count)")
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
				$result = $sampler.SampleWindow($WindowSeconds)
				if ($null -eq $result) {
					[ScriptControl]::StopOnFailure("sampling window $i failed for N=$count (did the app exit?)")
				}
				$breakdownEnd = [ProcessBreakdown]::Capture($sampler.HostProcessId, $identifier)
				$processes = [ProcessBreakdown]::Diff($breakdownStart, $breakdownEnd, $result.wallSeconds)
				$result | Add-Member -NotePropertyName processes -NotePropertyValue $processes
				$result | Add-Member -NotePropertyName windows -NotePropertyValue (Get-ArcaneUplinkWindows $sampler.HostProcessId)
				foreach ($row in $processes) {
					[Logger]::Logger.Log(("  {0,-40} pid {1,-6} {2,6}% CPU {3,7} MB RSS {4,7} MB private" -f $row.role, $row.pid, $row.cpuPercentOfOneCore, $row.rssMb, $row.privateMb), "DarkGray")
				}
				foreach ($window in $result.windows) {
					[Logger]::Logger.Log(("  window '{0}' visible={1}" -f $window.title, $window.visible), "DarkGray")
				}
				$results.Add($result)
				[Logger]::Logger.Log(("N={0} window {1}: {2}% of one core, total RSS peak {3} MB, {4} webview process(es)" -f `
							$count, $i, $result.cpuPercentOfOneCore, $result.peakTotalRssMb, $result.webviewProcessCount), "Green")
			}
			$report.AddCount($count, $results)
		}
	}
	finally {
		$controller.StopUi()
		$controller.StopAgent()
	}

	$report.PrintAndBudgetCheck()
	$jsonPath = $report.Save()
	[Logger]::Logger.Log("JSON written to $jsonPath", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
	Exit 1
}
finally {
	if ($configWriter) { $configWriter.Restore() }
}

#endregion Script Execution
