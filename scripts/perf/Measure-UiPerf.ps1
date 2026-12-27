using module '.\PerfCommon.psm1'
using module '.\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Measures the CPU and memory of the Arcane Uplink UI process with the main
	window visible on a chosen route (Resources by default) and hidden to the tray, against the
	UI budgets (visible <=15% of one core and <=400MB, hidden <=1% of one core).

.DESCRIPTION
	The iced app is one `uplink-ui` process: the main window and every widget
	window live in it, so process CPU and working set are the UI's own cost.
	For each repeat the script launches a fresh process, lets it settle, samples
	the visible state, then hides the main window through the app's real
	close-to-tray path (WM_CLOSE with closeToTrayEnabled in tray.json), settles
	again and samples the hidden state. Sampling reuses UiProcessSampler from
	PerfCommon.psm1. Peak working set is the RSS figure.

	widgets.json is emptied for the run so no widget window is part of either
	state. ui.json (theme, motion), tray.json and widgets.json are backed up
	before the first write and restored afterwards, even on failure; their
	SHA-256 before and after is printed and stored in the result JSON. The
	script refuses to start while another development `uplink-ui` is running,
	and fails rather than measure a visible window as hidden when the hide is
	not confirmed (no tray icon on the machine).

	The result JSON records the renderer line from uplink-ui.log and the agent
	that was reachable, because software rendering and an agent feed change the
	numbers.

	Needs a UI built with the dev identity (see lib/DevIdentity.psm1), so an
	installed Arcane Uplink and its service may stay running:
	`cargo build --release -p uplink-app -p uplink-agent --features
	uplink-app/dev-identity,uplink-agent/dev-identity --target-dir
	target/dev-identity`.

.PARAMETER Seconds
	Sampling window per state and repeat. Default 60.

.PARAMETER Repeats
	Launches (each with one visible and one hidden window). Default 1; the
	median is reported when more than one.

.PARAMETER SettleSeconds
	Wait after launch and after the hide before sampling. Default 15.

.PARAMETER Theme
	Theme id. Default glass.

.PARAMETER Route
	Route the app is launched on (`--route`), so the visible and hidden states
	are measured with that page as the one the hidden window last showed.
	Default resources, which keeps older result rows comparable; overview is
	the app's own default route.

.PARAMETER UiExe
	Path to uplink-ui. Defaults to target/dev-identity/release/uplink-ui.exe,
	then debug. A build without the dev identity is refused.

.PARAMETER OutputDir
	Directory for the result JSON. Default target/perf/results.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-UiPerf.ps1 -Repeats 3

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-UiPerf.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 600)]
	[int]$Seconds = 60,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 10)]
	[int]$Repeats = 1,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 120)]
	[int]$SettleSeconds = 15,

	[Parameter(Mandatory = $false)]
	[ValidateSet("arcane", "bubblegum", "glass", "hacker", "tron")]
	[string]$Theme = "glass",

	[Parameter(Mandatory = $false)]
	[ValidateSet("overview", "resources", "software", "network", "network/map", "resources/memory", "reachability", "alerts", "events", "widgets", "settings", "about")]
	[string]$Route = "resources",

	[Parameter(Mandatory = $false)]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[string]$OutputDir
)

function Get-MedianResult([object[]]$Samples) {
	$valid = @($Samples | Where-Object { $_ })
	if ($valid.Count -eq 0) { return $null }
	$mid = [int][math]::Floor($valid.Count / 2)
	$byCpu = @($valid | Sort-Object cpuPercentOfOneCore)
	$byRss = @($valid | Sort-Object peakRssMb)
	return [pscustomobject]@{
		repeats             = $valid.Count
		cpuPercentOfOneCore = $byCpu[$mid].cpuPercentOfOneCore
		cpuMin              = $byCpu[0].cpuPercentOfOneCore
		cpuMax              = $byCpu[$valid.Count - 1].cpuPercentOfOneCore
		peakRssMb           = $byRss[$mid].peakRssMb
		meanRssMb           = $byRss[$mid].meanRssMb
		privateMb           = $byRss[$mid].privateMb
	}
}

$startTime = Get-Date
$config = $null
try {
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - UI CPU and memory harness", "Cyan")

	$blocked = [UiLauncher]::Preflight()
	if ($blocked) { [ScriptControl]::StopOnFailure($blocked) }
	$exe = [UiLauncher]::ResolveExe($repoRoot, $UiExe)
	if (-not $exe -or -not (Test-Path $exe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: $([DevIdentity]::BuildCommand)")
	}
	$problem = [DevIdentity]::BinaryProblem($exe, [DevIdentity]::AppId)
	if ($problem) { [ScriptControl]::StopOnFailure($problem) }
	if ($exe -match "\\debug\\") {
		[Logger]::Logger.Log("measuring a debug build - not representative of a release build's cost", "Yellow")
	}
	if (-not $OutputDir) { $OutputDir = Join-Path $repoRoot "target\perf\results" }
	New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

	$agent = [AgentAvailability]::Describe()
	[Logger]::Logger.Log("agent reachable: $agent", "DarkGray")

	$config = [UiRunConfig]::new()
	$config.BackupAll()
	$config.Apply($Theme, "auto", $true)

	$visibleRuns = New-Object System.Collections.Generic.List[object]
	$hiddenRuns = New-Object System.Collections.Generic.List[object]
	$renderer = "unknown"
	for ($run = 1; $run -le $Repeats; $run++) {
		[Logger]::Logger.Log("repeat ${run}/${Repeats}: launching the UI on the $Route route", "Cyan")
		$process = [UiLauncher]::Launch($exe, [UiLauncher]::RouteArguments($Route), @{})
		try {
			$sampler = [UiProcessSampler]::new()
			if (-not $sampler.BindToProcess($process)) {
				[ScriptControl]::StopOnFailure("uplink-ui did not stay running after launch")
			}
			if (-not [UiWindows]::WaitMainVisible($process.Id, 30)) {
				[ScriptControl]::StopOnFailure("the main window did not appear within 30s")
			}
			$renderer = [UiLauncher]::RendererLine()
			Start-Sleep -Seconds $SettleSeconds

			[Logger]::Logger.Log("sampling the visible window for $Seconds s ($renderer)", "DarkGray")
			$visible = $sampler.SampleWindow($Seconds)
			if (-not $visible) { [ScriptControl]::StopOnFailure($sampler.LastFailure.message) }
			$visibleRuns.Add($visible)

			$hideFailure = [UiWindows]::HideMainToTray($process.Id, 30)
			if ($hideFailure) {
				[ScriptControl]::StopOnFailure("could not hide the main window to the tray - not measuring a visible window as hidden: $hideFailure")
			}
			Start-Sleep -Seconds $SettleSeconds
			[Logger]::Logger.Log("sampling the hidden window for $Seconds s", "DarkGray")
			$hidden = $sampler.SampleWindow($Seconds)
			if (-not $hidden) { [ScriptControl]::StopOnFailure($sampler.LastFailure.message) }
			$hiddenRuns.Add($hidden)
		}
		finally {
			[UiLauncher]::Stop($process)
		}
	}

	$visibleMedian = Get-MedianResult $visibleRuns
	$hiddenMedian = Get-MedianResult $hiddenRuns
	$rows = [UiBudget]::Rows($visibleMedian, $hiddenMedian)
	Write-Host ""
	foreach ($row in $rows) {
		$color = if ($row.verdict -eq "PASS") { "Green" } elseif ($row.verdict -eq "FAIL") { "Red" } else { "Yellow" }
		[Logger]::Logger.Log(("{0,-50} budget <= {1,-6} measured {2,-8} {3}" -f $row.metric, $row.budget, $row.measured, $row.verdict), $color)
	}

	$output = [ordered]@{
		harness  = "Measure-UiPerf"
		machine  = [MachineState]::Capture()
		renderer = $renderer
		agent    = $agent
		theme    = $Theme
		route    = $Route
		uiExe    = $exe
		seconds  = $Seconds
		visible  = $visibleMedian
		hidden   = $hiddenMedian
		rows     = $rows
		visibleRuns = $visibleRuns.ToArray()
		hiddenRuns  = $hiddenRuns.ToArray()
	}
	$outPath = Join-Path $OutputDir ("ui-perf-{0}.json" -f (Get-Date -Format "yyyyMMdd-HHmmss"))
	$output | ConvertTo-Json -Depth 8 | Set-Content -Path $outPath -Encoding UTF8
	[Logger]::Logger.Log("wrote $outPath", "DarkGray")
}
finally {
	if ($config) {
		$config.RestoreAll()
		$hashes = $config.Hashes()
		$restored = $config.AllMatchOriginal()
		[Logger]::Logger.Log("config restored byte-identically: $restored", $(if ($restored) { "DarkGray" } else { "Red" }))
		foreach ($key in ($hashes.Keys | Sort-Object)) {
			[Logger]::Logger.Log("  $key = $($hashes[$key])", "DarkGray")
		}
	}
}
[ScriptControl]::StopExecution($startTime)
