using module '.\PerfCommon.psm1'

<#
.SYNOPSIS
	Samples the Arcane Uplink UI (Tauri host + WebView2 subprocesses) against
	item 4-4's UI budgets, per effects tier.

.DESCRIPTION
	The UI budgets (<=15% of one core and <=400MB RSS visible, <=1% CPU
	hidden) can only be measured against a real WebView2 render, so this
	script does not launch or drive the app - a human does that, then runs
	this to sample it. It finds the Tauri host process and every
	msedgewebview2.exe subprocess belonging to the app's bundle identifier,
	samples CPU and RSS once per second for a fixed window, repeats for a
	median and spread, and writes JSON including the tier the operator says
	was active and the machine state at the time.

	The effects tier is NOT settable from outside the app: it is chosen by
	EffectsTierProvider (GPU/platform auto-detection) or pinned by the user
	in Settings -> Theme -> effects tier, persisted in the WebView's
	localStorage (ui/src/app/store/uiStore.ts). -Tier therefore only labels
	the output; the operator must set it in the UI first. See
	scripts/perf/README.md for the click-by-click procedure.

.PARAMETER Tier
	The tier that is actually pinned in Settings (full, reduced, minimal, or
	auto). Recorded in the JSON; the script cannot verify or change it.

.PARAMETER State
	visible (dashboard on screen) or hidden (minimised / closed to tray).

.PARAMETER Route
	Free-text note of the route under test, e.g. "resources" or
	"network-live-500". Recorded in the JSON.

.PARAMETER WindowSeconds
	Length of each sampling window. Default 60.

.PARAMETER Repeats
	Sampling windows per invocation. Default 3 (median + spread).

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Tier full -State visible -Route resources

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Tier minimal -State hidden -Route resources

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-UiPerf.ps1 (item 4-4)

	FPS is not sampled here. The app computes a rolling FPS internally
	(ui/src/design/effects/tier/FpsSampler.ts) but does not expose it to a
	native caller, so frame rate must be read from WebView devtools. CPU and
	RSS are fully observable from outside and are what this script reports.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateSet("full", "reduced", "minimal", "auto")]
	[string]$Tier,

	[Parameter(Mandatory = $false)]
	[ValidateSet("visible", "hidden")]
	[string]$State = "visible",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Route = "unspecified",

	[Parameter(Mandatory = $false)]
	[ValidateRange(10, 3600)]
	[int]$WindowSeconds = 60,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 3
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - UI performance budget harness", "Cyan")

	$machine = [MachineState]::Capture()
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores", "DarkGray")
	[Logger]::Logger.Log("Tier (as reported by operator): $Tier | state: $State | route: $Route", "DarkGray")

	$sampler = [UiProcessSampler]::new()
	if (-not $sampler.Discover()) {
		[ScriptControl]::StopOnFailure("No Arcane Uplink UI process found. Start the app first (see scripts/perf/README.md), then re-run.")
	}
	[Logger]::Logger.Log("Found host PID $($sampler.HostProcessId) plus $($sampler.WebViewProcessIds.Count) WebView2 subprocesses", "DarkGray")

	$results = New-Object System.Collections.Generic.List[psobject]
	for ($i = 1; $i -le $Repeats; $i++) {
		[Logger]::Logger.Log("window $i/$Repeats (${WindowSeconds}s)", "DarkGray")
		$result = $sampler.SampleWindow($WindowSeconds)
		if ($null -eq $result) {
			[ScriptControl]::StopOnFailure("sampling window $i failed (did the app exit?)")
		}
		$results.Add($result)
		[Logger]::Logger.Log(("window {0}: {1}% of one core, total RSS peak {2} MB" -f $i, $result.cpuPercentOfOneCore, $result.peakTotalRssMb), "Green")
	}

	$report = [UiBudgetReport]::new($repoRoot, $machine, $Tier, $State, $Route)
	$report.Results = $results
	$report.Print()
	$jsonPath = $report.Save()
	[Logger]::Logger.Log("JSON written to $jsonPath", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}

#endregion Script Execution

#region Classes
#
# Logger, ScriptControl, MachineState and UiProcessSampler moved to
# PerfCommon.ps1 (item 6-17) and are dot-sourced above; only the report class
# specific to this script's own UI-wide budget stays here.

class UiBudgetReport {
	[string]$RepoRoot
	[hashtable]$Machine
	[string]$Tier
	[string]$State
	[string]$Route
	[System.Collections.Generic.List[psobject]]$Results

	UiBudgetReport([string]$repoRoot, [hashtable]$machine, [string]$tier, [string]$state, [string]$route) {
		$this.RepoRoot = $repoRoot
		$this.Machine = $machine
		$this.Tier = $tier
		$this.State = $state
		$this.Route = $route
		$this.Results = New-Object System.Collections.Generic.List[psobject]
	}

	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	[void] Print() {
		$budgetCpu = if ($this.State -eq "hidden") { 1 } else { 15 }
		$cpu = [UiBudgetReport]::Median([double[]]($this.Results | ForEach-Object { $_.cpuPercentOfOneCore }))
		$rss = [UiBudgetReport]::Median([double[]]($this.Results | ForEach-Object { $_.peakTotalRssMb }))
		$cpuMin = ($this.Results | Measure-Object cpuPercentOfOneCore -Minimum).Minimum
		$cpuMax = ($this.Results | Measure-Object cpuPercentOfOneCore -Maximum).Maximum
		$rssMin = ($this.Results | Measure-Object peakTotalRssMb -Minimum).Minimum
		$rssMax = ($this.Results | Measure-Object peakTotalRssMb -Maximum).Maximum
		[Logger]::Logger.LogDisplay("Results - tier=$($this.Tier) state=$($this.State) route=$($this.Route)", "Cyan")
		[Logger]::Logger.Log("CPU median $cpu% of one core (spread $cpuMin-$cpuMax), budget <=$budgetCpu%", "Green")
		[Logger]::Logger.Log("Peak total RSS median $rss MB (spread $rssMin-$rssMax), budget <=400MB visible", "Green")
	}

	[string] Save() {
		$outDir = Join-Path $this.RepoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $outDir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$path = Join-Path $outDir "ui-perf-$($this.Tier)-$($this.State)-$stamp.json"
		@{
			machine = $this.Machine
			tier    = $this.Tier
			state   = $this.State
			route   = $this.Route
			windows = $this.Results
		} | ConvertTo-Json -Depth 8 | Set-Content -Path $path -Encoding UTF8
		return $path
	}
}

#endregion Classes
