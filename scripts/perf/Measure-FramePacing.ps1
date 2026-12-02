using module '.\PerfCommon.psm1'

<#
.SYNOPSIS
	Measures the frame pacing of the Arcane Uplink main window on the Overview
	route with an effects theme, without and with an agent feeding pillar data.

.DESCRIPTION
	Launches `uplink-ui` with UPLINK_FRAME_PROBE set (the in-app frame probe,
	crates/uplink-app/src/platform/frame_probe.rs). The probe records the
	interval between redraws of the main window - the effects scene schedules
	its own redraws, so this is the cadence the user sees - and writes p50, p95,
	p99, max and missed-frame figures as JSON every 10 s. A frame is missed
	when its interval exceeds 1.5 times the median. The first 10 s after launch
	are not recorded.

	Two passes, picked from the agent that is reachable:
	  detached - no agent: the app idles on its disconnected feed.
	  attached - a privileged agent: the installed service or an elevated
	             `uplink-agent console --privileged`. A release UI refuses a
	             plain console agent, so that does not count.
	Only one of them can run on a machine where the agent state cannot be
	changed (an installed service needs elevation to stop); the script says
	which pass it skipped and why, and prints the delta only when both ran.
	Passes are never faked: a skipped pass is reported as skipped.

	ui.json (theme, motion), tray.json and widgets.json are backed up before
	the first write and restored afterwards, even on failure; their SHA-256
	before and after is printed and stored in the result JSON. The script
	refuses to start while another `uplink-ui` is running.

	Needs a built UI: `cargo build --release -p uplink-app`.

.PARAMETER Seconds
	Measured span per pass, after the probe's own 10 s warmup. Default 60.

.PARAMETER Theme
	Theme id with an effects scene (arcane, bubblegum, glass, hacker, tron).
	Default tron.

.PARAMETER Tier
	UPLINK_EFFECTS_TIER for the run (auto, off, low, high). Default high, so the
	scene runs whatever the adapter heuristics would pick.

.PARAMETER UiExe
	Path to uplink-ui. Defaults to target/release/uplink-ui.exe, then debug.

.PARAMETER OutputDir
	Directory for the result JSON. Default target/perf/results.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-FramePacing.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-FramePacing.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateRange(10, 600)]
	[int]$Seconds = 60,

	[Parameter(Mandatory = $false)]
	[ValidateSet("arcane", "bubblegum", "glass", "hacker", "tron")]
	[string]$Theme = "tron",

	[Parameter(Mandatory = $false)]
	[ValidateSet("auto", "off", "low", "high")]
	[string]$Tier = "high",

	[Parameter(Mandatory = $false)]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[string]$OutputDir
)

$script:ProbeWarmupSeconds = 10
$script:ProbeWriteIntervalSeconds = 10

function Invoke-FramePass([string]$Name, [string]$Exe, [string]$ProbePath, [int]$MeasureSeconds, [string]$ThemeId, [string]$EffectsTier) {
	[Logger]::Logger.Log("pass '$Name': launching the UI on the overview route", "Cyan")
	if (Test-Path $ProbePath) { Remove-Item -Path $ProbePath -Force }
	$environment = @{ UPLINK_FRAME_PROBE = $ProbePath; UPLINK_EFFECTS_TIER = $EffectsTier }
	$process = [UiLauncher]::Launch($Exe, @("--route", "overview"), $environment)
	try {
		Start-Sleep -Seconds 3
		if ($process.HasExited) {
			[ScriptControl]::StopOnFailure("uplink-ui exited right after launch (exit code $($process.ExitCode))")
		}
		if (-not [UiWindows]::WaitMainVisible($process.Id, 30)) {
			[ScriptControl]::StopOnFailure("the main window did not appear within 30s")
		}
		$renderer = [UiLauncher]::RendererLine()
		$timeout = $script:ProbeWarmupSeconds + $MeasureSeconds + (2 * $script:ProbeWriteIntervalSeconds) + 10
		[Logger]::Logger.Log("sampling $MeasureSeconds s after a $($script:ProbeWarmupSeconds) s warmup ($renderer)", "DarkGray")
		$summary = [FramePacingSummary]::WaitFor($ProbePath, $MeasureSeconds, $timeout)
		if (-not $summary) {
			[ScriptControl]::StopOnFailure("the frame probe wrote no summary covering $MeasureSeconds s within ${timeout}s - the scene produced no redraws, or the build predates the probe")
		}
		return [pscustomobject]@{ pass = $Name; renderer = $renderer; summary = $summary }
	}
	finally {
		[UiLauncher]::Stop($process)
	}
}

function Write-PassSummary($Result) {
	$s = $Result.summary
	[Logger]::Logger.Log(("{0,-9} frames={1} measured={2}s  p50={3}ms p95={4}ms p99={5}ms max={6}ms  missed={7}/{8} ({9}%)" -f $Result.pass, $s.frames, $s.measuredSeconds, $s.p50Ms, $s.p95Ms, $s.p99Ms, $s.maxMs, $s.missedFrames, $s.intervalsSampled, $s.missedPercent), "White")
}

$startTime = Get-Date
$config = $null
try {
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - frame pacing harness", "Cyan")

	$blocked = [UiLauncher]::Preflight()
	if ($blocked) { [ScriptControl]::StopOnFailure($blocked) }
	$exe = [UiLauncher]::ResolveExe($repoRoot, $UiExe)
	if (-not $exe -or -not (Test-Path $exe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: cargo build --release -p uplink-app")
	}
	if ($exe -match "\\debug\\") {
		[Logger]::Logger.Log("measuring a debug build - not representative of a release build's pacing", "Yellow")
	}
	if (-not $OutputDir) { $OutputDir = Join-Path $repoRoot "target\perf\results" }
	New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null

	$agent = [AgentAvailability]::Describe()
	[Logger]::Logger.Log("agent reachable: $agent", "DarkGray")
	$passes = New-Object System.Collections.Generic.List[string]
	$skipped = @{}
	if ($agent -eq "none") {
		$passes.Add("detached")
		$skipped["attached"] = "no privileged agent is running: start the service or an elevated 'uplink-agent console --privileged' and run again"
	}
	else {
		$passes.Add("attached")
		$skipped["detached"] = "an agent ($agent) is running and stopping it needs elevation: stop it and run again"
	}
	foreach ($name in $skipped.Keys) {
		[Logger]::Logger.Log("pass '$name' skipped: $($skipped[$name])", "Yellow")
	}

	$config = [UiRunConfig]::new()
	$config.BackupAll()
	$config.Apply($Theme, "full", $false)

	$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
	$results = @{}
	foreach ($name in $passes) {
		$probePath = Join-Path $OutputDir "frame-probe-$name-$stamp.json"
		$results[$name] = Invoke-FramePass $name $exe $probePath $Seconds $Theme $Tier
	}

	Write-Host ""
	foreach ($name in @("detached", "attached")) {
		if ($results.ContainsKey($name)) { Write-PassSummary $results[$name] }
	}
	$delta = $null
	if ($results.ContainsKey("detached") -and $results.ContainsKey("attached")) {
		$delta = [FramePacingSummary]::Delta($results["detached"].summary, $results["attached"].summary)
		[Logger]::Logger.Log(("delta (attached - detached): p50={0}ms p95={1}ms p99={2}ms max={3}ms missed={4} points" -f $delta.p50Ms, $delta.p95Ms, $delta.p99Ms, $delta.maxMs, $delta.missedPercent), "White")
	}

	$output = [ordered]@{
		harness      = "Measure-FramePacing"
		machine      = [MachineState]::Capture()
		theme        = $Theme
		effectsTier  = $Tier
		uiExe        = $exe
		agent        = $agent
		skippedPasses = $skipped
		passes       = @($results.Values)
		delta        = $delta
	}
	$outPath = Join-Path $OutputDir "frame-pacing-$stamp.json"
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
