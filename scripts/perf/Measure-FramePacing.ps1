using module '.\PerfCommon.psm1'
using module '.\lib\DevIdentity.psm1'
using module '.\lib\UiInput.psm1'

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
	  attached - an agent serves the development endpoint (or
	             ARCANE_UPLINK_ENDPOINT): `uplink-agent console`, with
	             --privileged for the privileged collectors. The installed
	             service is never used.
	One run makes one of the two passes, whichever the running agent allows;
	the script says which pass it skipped and why, and prints the delta only
	when both ran.
	Passes are never faked: a skipped pass is reported as skipped.

	ui.json (theme, motion), tray.json and widgets.json are backed up before
	the first write and restored afterwards, even on failure; their SHA-256
	before and after is printed and stored in the result JSON. The script
	refuses to start while another development `uplink-ui` is running.

	With -HoverSidebar the collapsed sidebar is measured instead (sidebar_collapsed
	is seeded in ui.json): per agent state, one run with the cursor parked outside
	the window and one with it sweeping down the collapsed nav icons, one dwell
	per icon, so the hover cost shows as the difference between the two.

	Needs a UI built with the dev identity (see lib/DevIdentity.psm1), so an
	installed Arcane Uplink and its service may stay running:
	`cargo build --release -p uplink-app -p uplink-agent --features
	uplink-app/dev-identity,uplink-agent/dev-identity --target-dir
	target/dev-identity`.

.PARAMETER Seconds
	Measured span per pass, after the probe's own 10 s warmup. Default 60.

.PARAMETER Theme
	Theme id with an effects scene (arcane, bubblegum, glass, hacker, tron).
	Default tron.

.PARAMETER Tier
	UPLINK_EFFECTS_TIER for the run (auto, off, low, high). Default high, so the
	scene runs whatever the adapter heuristics would pick.

.PARAMETER HoverSidebar
	Measure the collapsed-sidebar hover sweep against a cursor-outside baseline.

.PARAMETER ExpandedSidebar
	With -HoverSidebar, keep the sidebar expanded and sweep the entry that carries
	a tooltip (Reachability) and its neighbour, so tooltips re-arm every dwell.

.PARAMETER Page
	Route to measure on (overview, resources, installs, network, network/map, resources/memory, reachability,
	alerts, events, widgets, settings, about). Default overview.

.PARAMETER DwellMs
	Milliseconds the sweep rests on each icon with -HoverSidebar. Default 600.

.PARAMETER TitleBarHeight
	Logical height of the custom title bar above the sidebar. Default 40.

.PARAMETER ToggleRowHeight
	Logical height of the sidebar toggle row above the entries. Default 20.

.PARAMETER UiExe
	Path to uplink-ui. Defaults to target/dev-identity/release/uplink-ui.exe,
	then debug. A build without the dev identity is refused.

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
	[switch]$HoverSidebar,

	[Parameter(Mandatory = $false)]
	[switch]$ExpandedSidebar,

	[Parameter(Mandatory = $false)]
	[ValidateSet("overview", "resources", "installs", "network", "network/map", "resources/memory", "reachability", "alerts", "events", "widgets", "settings", "about")]
	[string]$Page = "overview",

	[Parameter(Mandatory = $false)]
	[ValidateRange(100, 5000)]
	[int]$DwellMs = 600,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 500)]
	[int]$TitleBarHeight = 40,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 200)]
	[int]$ToggleRowHeight = 20,

	[Parameter(Mandatory = $false)]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[string]$OutputDir
)

$script:ProbeWarmupSeconds = 10
$script:ProbeWriteIntervalSeconds = 10

# Polls the probe file while driving the cursor: parked outside the window, or
# sweeping the collapsed sidebar icons.
function Wait-WithCursor($Process, [string]$ProbePath, [int]$MeasureSeconds, [int]$TimeoutSeconds, [string]$Cursor) {
	$main = [UiWindows]::FindMain($Process.Id)
	if (-not $main) { [ScriptControl]::StopOnFailure("the main window was not found for the cursor") }
	$hover = [SidebarHover]::new($main.Handle, $DwellMs, $TitleBarHeight, $ToggleRowHeight)
	$hover.Expanded = [bool]$ExpandedSidebar
	$hover.Prepare()
	$clock = [System.Diagnostics.Stopwatch]::StartNew()
	$lastRead = -1000
	while ($clock.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
		if ($Cursor -eq "sweep") { $hover.Tick($clock.ElapsedMilliseconds) | Out-Null }
		else { $hover.MoveToPark() }
		if ($clock.ElapsedMilliseconds - $lastRead -ge 1000) {
			$lastRead = $clock.ElapsedMilliseconds
			$summary = [FramePacingSummary]::TryRead($ProbePath, $MeasureSeconds)
			if ($summary) { return $summary }
		}
		Start-Sleep -Milliseconds 100
	}
	return $null
}

function Invoke-FramePass([string]$Name, [string]$Exe, [string]$ProbePath, [int]$MeasureSeconds, [string]$ThemeId, [string]$EffectsTier, [string]$Route, [string]$Cursor) {
	[Logger]::Logger.Log("pass '$Name': launching the UI on the $Route route", "Cyan")
	if (Test-Path $ProbePath) { Remove-Item -Path $ProbePath -Force }
	$environment = @{ UPLINK_FRAME_PROBE = $ProbePath; UPLINK_EFFECTS_TIER = $EffectsTier }
	$process = [UiLauncher]::Launch($Exe, @("--route", $Route), $environment)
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
		$summary = if ($Cursor) {
			Wait-WithCursor $process $ProbePath $MeasureSeconds $timeout $Cursor
		}
		else {
			[FramePacingSummary]::WaitFor($ProbePath, $MeasureSeconds, $timeout)
		}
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
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: $([DevIdentity]::BuildCommand)")
	}
	$problem = [DevIdentity]::BinaryProblem($exe, [DevIdentity]::AppId)
	if ($problem) { [ScriptControl]::StopOnFailure($problem) }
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
		$skipped["attached"] = "no development agent is running: start one ('cargo xtask agent') and run again"
	}
	else {
		$passes.Add("attached")
		$skipped["detached"] = "an agent ($agent) is running: stop it and run again"
	}
	foreach ($name in $skipped.Keys) {
		[Logger]::Logger.Log("pass '$name' skipped: $($skipped[$name])", "Yellow")
	}

	$config = [UiRunConfig]::new()
	$config.BackupAll()
	$config.Apply($Theme, "full", $false)
	if ($HoverSidebar) { $config.ApplySidebarCollapsed(-not $ExpandedSidebar) }

	$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
	$results = @{}
	$delta = $null
	if ($HoverSidebar) {
		$name = $passes[0]
		foreach ($cursor in @("outside", "sweep")) {
			$key = "$name-$cursor"
			$probePath = Join-Path $OutputDir "frame-probe-$key-$stamp.json"
			$results[$key] = Invoke-FramePass $key $exe $probePath $Seconds $Theme $Tier $Page $cursor
		}
	}
	else {
		foreach ($name in $passes) {
			$probePath = Join-Path $OutputDir "frame-probe-$name-$stamp.json"
			$results[$name] = Invoke-FramePass $name $exe $probePath $Seconds $Theme $Tier $Page ""
		}
	}

	Write-Host ""
	foreach ($name in @("detached", "attached", "detached-outside", "detached-sweep", "attached-outside", "attached-sweep")) {
		if ($results.ContainsKey($name)) { Write-PassSummary $results[$name] }
	}
	if ($HoverSidebar) {
		$agentName = $passes[0]
		$delta = [FramePacingSummary]::Delta($results["$agentName-outside"].summary, $results["$agentName-sweep"].summary)
		[Logger]::Logger.Log(("delta (sweep - outside): p50={0}ms p95={1}ms p99={2}ms max={3}ms missed={4} points" -f $delta.p50Ms, $delta.p95Ms, $delta.p99Ms, $delta.maxMs, $delta.missedPercent), "White")
	}
	elseif ($results.ContainsKey("detached") -and $results.ContainsKey("attached")) {
		$delta = [FramePacingSummary]::Delta($results["detached"].summary, $results["attached"].summary)
		[Logger]::Logger.Log(("delta (attached - detached): p50={0}ms p95={1}ms p99={2}ms max={3}ms missed={4} points" -f $delta.p50Ms, $delta.p95Ms, $delta.p99Ms, $delta.maxMs, $delta.missedPercent), "White")
	}

	$output = [ordered]@{
		harness      = "Measure-FramePacing"
		machine      = [MachineState]::Capture()
		theme        = $Theme
		page         = $Page
		hoverSidebar = [bool]$HoverSidebar
		expandedSidebar = [bool]$ExpandedSidebar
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
