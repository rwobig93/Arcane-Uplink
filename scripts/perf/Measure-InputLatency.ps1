using module '.\PerfCommon.psm1'
using module '.\lib\UiInput.psm1'
using module '.\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Measures sidebar click to page-visible latency of the Arcane Uplink main
	window (p50, p95, max over N clicks), optionally across a first-run warm-up
	window in one-minute buckets.

.DESCRIPTION
	Each probe clicks a sidebar entry with SendInput, then polls a screen capture
	of the content area every 20 ms until its mean per-channel difference from the
	capture taken just before the click exceeds the threshold (default 2.5). The
	time to that point is the click-to-visible latency. A click that shows nothing
	within the timeout is counted as a timeout at the timeout value.

	Two click modes:
	  NavOnly          - alternate between two sidebar entries.
	  NavPlusTitleBar  - a click on the themed title bar before every navigation,
	                     so title-bar handling is part of the measured path.

	The configuration the reported freezes happen in is selectable: -Renderer
	(wgpu or tiny-skia, written to ui.json), -ReducedMotion (default full) and
	-WidgetWindow (seeds widgets.json with one open Full-kind widget window).
	The operator's ui.json, tray.json and widgets.json are backed up first and
	restored byte-identically afterwards, even on failure. Every result row
	records the renderer, motion mode, widget state and executable path.

	Only development builds are driven (see lib/DevIdentity.psm1), so an
	installed Arcane Uplink and its service may stay running.

	-WarmUp starts the UI against a fresh data directory: a temporary
	ARCANE_UPLINK_DATA_DIR root with its own `uplink-agent console --privileged`
	on its own endpoint (needs an elevated shell, and no other development agent
	may be running). It repeats the
	click probe, reads the UPLINK_FRAME_PROBE summary and samples the UI and
	agent process CPU in one-minute buckets for -WarmUpMinutes, then optionally
	re-measures the same install with -SteadyState. Every row states its phase.
	Frame probe figures are the probe's running summary at the end of each
	bucket, not per-bucket values. The temporary directory is removed afterwards;
	the operator's own data directory is never used.

	Log counts per bucket are the number of new uplink-ui.log lines matching
	"event", "toast" and "drop|queue"; they are a hint, not a count of app events.

.PARAMETER ExePath
	Path to uplink-ui. Defaults to target/triage-opt/release/uplink-ui.exe, then
	target/dev-identity/release/uplink-ui.exe. A build without the dev identity
	is refused.

.PARAMETER AgentExePath
	Path to uplink-agent for -WarmUp. Defaults to the file next to the UI exe.

.PARAMETER Renderer
	wgpu or tiny-skia. Default wgpu.

.PARAMETER ReducedMotion
	ui.json reduced_motion: full, reduce or auto. Default full.

.PARAMETER WidgetWindow
	Seed one open Full-kind widget window.

.PARAMETER Mode
	NavOnly or NavPlusTitleBar. Default NavOnly.

.PARAMETER Clicks
	Clicks per measurement (per bucket in -WarmUp). Default 20.

.PARAMETER Threshold
	Mean per-channel difference that counts as a visible change. Default 2.5.

.PARAMETER WarmUp
	First-run warm-up mode against a fresh data directory.

.PARAMETER WarmUpMinutes
	Length of the warm-up window in one-minute buckets. Default 5.

.PARAMETER SteadyState
	With -WarmUp, re-measure the same install after the window.

.PARAMETER SteadyBuckets
	One-minute buckets measured by -SteadyState. Default 3.

.PARAMETER SidebarWidth
	Width in pixels of the sidebar, excluded from the content capture. Default 240.

.PARAMETER TitleBarHeight
	Height in pixels of the title bar, excluded from the content capture. Default 40.

.PARAMETER OutputDir
	Directory for the result JSON. Default target/perf/results.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-InputLatency.ps1 -WidgetWindow

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-InputLatency.ps1 -WarmUp -SteadyState -WidgetWindow

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-InputLatency.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[string]$ExePath,

	[Parameter(Mandatory = $false)]
	[string]$AgentExePath,

	[Parameter(Mandatory = $false)]
	[ValidateSet("wgpu", "tiny-skia")]
	[string]$Renderer = "wgpu",

	[Parameter(Mandatory = $false)]
	[ValidateSet("full", "reduce", "auto")]
	[string]$ReducedMotion = "full",

	[Parameter(Mandatory = $false)]
	[switch]$WidgetWindow,

	[Parameter(Mandatory = $false)]
	[ValidateSet("NavOnly", "NavPlusTitleBar")]
	[string]$Mode = "NavOnly",

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 500)]
	[int]$Clicks = 20,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0.1, 100)]
	[double]$Threshold = 2.5,

	[Parameter(Mandatory = $false)]
	[switch]$WarmUp,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 120)]
	[int]$WarmUpMinutes = 5,

	[Parameter(Mandatory = $false)]
	[switch]$SteadyState,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 60)]
	[int]$SteadyBuckets = 3,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 2000)]
	[int]$SidebarWidth = 240,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 500)]
	[int]$TitleBarHeight = 40,

	[Parameter(Mandatory = $false)]
	[string]$OutputDir
)

#region Classes

# Percentile and summary math over latency samples in milliseconds.
class LatencyStats {
	# Nearest-rank percentile: the smallest value with at least p percent of the
	# samples at or below it.
	static [double] Percentile([double[]]$values, [double]$percent) {
		if (-not $values -or $values.Count -eq 0) { return [double]::NaN }
		$sorted = $values | Sort-Object
		$rank = [int][math]::Ceiling(($percent / 100.0) * $sorted.Count)
		if ($rank -lt 1) { $rank = 1 }
		return [double]@($sorted)[$rank - 1]
	}

	static [bool] ExceedsThreshold([double]$meanDiff, [double]$threshold) {
		return $meanDiff -gt $threshold
	}

	static [psobject] Summarize([double[]]$values, [int]$timeouts) {
		$count = if ($values) { $values.Count } else { 0 }
		return [pscustomobject]@{
			clicks   = $count
			timeouts = $timeouts
			p50Ms    = [math]::Round([LatencyStats]::Percentile($values, 50), 1)
			p95Ms    = [math]::Round([LatencyStats]::Percentile($values, 95), 1)
			maxMs    = if ($count -gt 0) { [math]::Round(($values | Measure-Object -Maximum).Maximum, 1) } else { [double]::NaN }
		}
	}
}

# Splits warm-up samples ({ elapsedSeconds; latencyMs; timedOut }) into
# one-minute buckets counted from the start of the window.
class WarmUpBuckets {
	static [int]$BucketSeconds = 60

	static [int] IndexFor([double]$elapsedSeconds) {
		if ($elapsedSeconds -lt 0) { return 0 }
		return [int][math]::Floor($elapsedSeconds / [WarmUpBuckets]::BucketSeconds)
	}

	# One row per bucket index that holds at least one sample, in order.
	static [array] Group([object[]]$samples) {
		$byBucket = @{}
		foreach ($sample in $samples) {
			$index = [WarmUpBuckets]::IndexFor([double]$sample.elapsedSeconds)
			if (-not $byBucket.ContainsKey($index)) { $byBucket[$index] = New-Object System.Collections.Generic.List[object] }
			$byBucket[$index].Add($sample)
		}
		$rows = @()
		foreach ($index in ($byBucket.Keys | Sort-Object)) {
			$group = $byBucket[$index]
			$values = [double[]]@($group | ForEach-Object { $_.latencyMs })
			$timeouts = @($group | Where-Object { $_.timedOut }).Count
			$stats = [LatencyStats]::Summarize($values, $timeouts)
			$stats | Add-Member -NotePropertyName bucket -NotePropertyValue ($index + 1)
			$rows += $stats
		}
		return $rows
	}
}

# The ui.json, widgets.json and data directory content a run seeds. Only the
# keys a measurement needs are written; the operator's other ui.json settings
# are kept.
class LatencySeed {
	# ui.json `renderer` values (crates/uplink-app/src/config/model.rs).
	static [string] RendererValue([string]$renderer) {
		if ($renderer -eq "wgpu") { return "gpu" }
		if ($renderer -eq "tiny-skia") { return "software" }
		throw "unknown renderer '$renderer'"
	}

	static [string] UiJson([string]$existingJson, [string]$renderer, [string]$reducedMotion) {
		$settings = if ($existingJson) { $existingJson | ConvertFrom-Json } else { [pscustomobject]@{ version = 1 } }
		$pairs = @(@("renderer", [LatencySeed]::RendererValue($renderer)), @("reduced_motion", $reducedMotion))
		foreach ($pair in $pairs) {
			if ($settings.PSObject.Properties[$pair[0]]) { $settings.($pair[0]) = $pair[1] }
			else { $settings | Add-Member -NotePropertyName $pair[0] -NotePropertyValue $pair[1] }
		}
		return ($settings | ConvertTo-Json -Depth 8)
	}

	# Shape of crates/uplink-host/src/widgets/config.rs; the Full widget's
	# default size matches Measure-WidgetPerf.ps1's WidgetKindSizes.
	static [string] WidgetsJson([bool]$widgetOpen) {
		$widgets = @()
		if ($widgetOpen) {
			$widgets += [ordered]@{
				id       = "latency-0"
				kind     = "full"
				mode     = "window"
				open     = $true
				geometry = [ordered]@{ width = 940; height = 48 }
				settings = $null
			}
		}
		return ([ordered]@{
				version                = 1
				keepOpenWhenMainClosed = $true
				widgets                = @($widgets)
			} | ConvertTo-Json -Depth 8)
	}
}

# Where a warm-up run keeps its throwaway agent data.
class FreshDataDirectory {
	static [string] NewPath() {
		return (Join-Path ([System.IO.Path]::GetTempPath()) "arcane-uplink-latency-$([guid]::NewGuid().ToString('N'))")
	}

	# True only for a path under the system temp directory that is not, and does
	# not contain, any of the operator's own data roots.
	static [bool] IsTemporary([string]$path) {
		if (-not $path) { return $false }
		$full = [System.IO.Path]::GetFullPath($path).TrimEnd("\")
		$temp = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath()).TrimEnd("\")
		if (-not $full.StartsWith($temp + "\", [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
		foreach ($root in @($env:APPDATA, $env:ProgramData)) {
			if (-not $root) { continue }
			$rootFull = [System.IO.Path]::GetFullPath($root).TrimEnd("\")
			if ($full.StartsWith($rootFull + "\", [System.StringComparison]::OrdinalIgnoreCase) -or $full -ieq $rootFull) { return $false }
		}
		return $true
	}
}

# Counts new log lines of a growing file that match a pattern.
class LogCounter {
	[string]$Path
	[int]$Seen

	LogCounter([string]$path) {
		$this.Path = $path
		$this.Seen = if (Test-Path $path) { @(Get-Content -Path $path -ErrorAction SilentlyContinue).Count } else { 0 }
	}

	static [int] CountMatches([string[]]$lines, [string]$pattern) {
		if (-not $lines) { return 0 }
		return @($lines | Where-Object { $_ -match $pattern }).Count
	}

	# Lines added since the previous call; $null when the log is missing.
	[string[]] NewLines() {
		if (-not (Test-Path $this.Path)) { return $null }
		$all = @(Get-Content -Path $this.Path -ErrorAction SilentlyContinue)
		$fresh = if ($all.Count -gt $this.Seen) { $all[$this.Seen..($all.Count - 1)] } else { @() }
		$this.Seen = $all.Count
		return [string[]]$fresh
	}
}

# Clicks and the screen-diff poll against the one main window.
class ClickProbe {
	[IntPtr]$Handle
	[int]$SidebarWidth
	[int]$TitleBarHeight
	[double]$Threshold
	[int]$TimeoutMs = 6000
	[int]$PollMs = 20
	# Starts at 1 so the first click targets the entry the app is not already on
	# (it opens on Overview, the first entry).
	[int]$Toggle = 1

	ClickProbe([IntPtr]$handle, [int]$sidebarWidth, [int]$titleBarHeight, [double]$threshold) {
		$this.Handle = $handle
		$this.SidebarWidth = $sidebarWidth
		$this.TitleBarHeight = $titleBarHeight
		$this.Threshold = $threshold
	}

	# Two sidebar entry centres a fixed distance apart, alternated so every click
	# changes the page.
	[int[]] NavPoint([object]$rect) {
		$x = $rect.Left + [int]($this.SidebarWidth / 2)
		$y = $rect.Top + $this.TitleBarHeight + 60 + (50 * ($this.Toggle % 2))
		$this.Toggle++
		return @($x, $y)
	}

	# One probe: returns @{ latencyMs; timedOut }.
	[hashtable] Probe([bool]$titleBarFirst) {
		$native = [type]"ArcaneUplinkInput.Native"
		$native::Focus($this.Handle) | Out-Null
		Start-Sleep -Milliseconds 150
		$rect = $native::WindowRect($this.Handle)
		$cx = $rect.Left + $this.SidebarWidth
		$cy = $rect.Top + $this.TitleBarHeight
		$cw = $rect.Right - $cx
		$ch = $rect.Bottom - $cy
		if ($titleBarFirst) {
			$native::Click([int](($rect.Left + $rect.Right) / 2), $rect.Top + [int]($this.TitleBarHeight / 2))
			Start-Sleep -Milliseconds 150
		}
		$before = $native::Capture($cx, $cy, $cw, $ch)
		$point = $this.NavPoint($rect)
		# iced hit-tests a press at the last cursor position it saw, so the cursor
		# must have been moved and observed before the press.
		$native::MoveCursor($point[0], $point[1])
		Start-Sleep -Milliseconds 60
		$clock = [System.Diagnostics.Stopwatch]::StartNew()
		$native::Press()
		while ($clock.ElapsedMilliseconds -lt $this.TimeoutMs) {
			Start-Sleep -Milliseconds $this.PollMs
			$now = $native::Capture($cx, $cy, $cw, $ch)
			if ([LatencyStats]::ExceedsThreshold($native::MeanAbsDiff($before, $now), $this.Threshold)) {
				return @{ latencyMs = [double]$clock.ElapsedMilliseconds; timedOut = $false }
			}
		}
		return @{ latencyMs = [double]$this.TimeoutMs; timedOut = $true }
	}
}
#endregion Classes

#region Script Execution
$script:ProbeWriteIntervalSeconds = 10

function Get-ProcessCpuSeconds([int]$ProcessId) {
	$proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
	if (-not $proc) { return $null }
	return [double]$proc.CPU
}

function Invoke-Bucket([string]$Phase, [int]$Bucket, [object]$Probe, [int]$ClickCount, [bool]$TitleBar, [int]$UiPid, [object]$AgentPid, [string]$ProbePath, [object]$Log, [hashtable]$Context, [datetime]$BucketStart) {
	$uiCpuStart = Get-ProcessCpuSeconds $UiPid
	$agentCpuStart = if ($AgentPid) { Get-ProcessCpuSeconds $AgentPid } else { $null }
	$latencies = New-Object System.Collections.Generic.List[double]
	$timeouts = 0
	$spacing = [math]::Max(0.5, (50.0 / $ClickCount))
	for ($i = 0; $i -lt $ClickCount; $i++) {
		$result = $Probe.Probe($TitleBar)
		$latencies.Add($result.latencyMs)
		if ($result.timedOut) { $timeouts++ }
		Start-Sleep -Milliseconds ([int]($spacing * 1000))
	}
	$remaining = 60 - ((Get-Date) - $BucketStart).TotalSeconds
	if ($Phase -ne "single" -and $remaining -gt 0) { Start-Sleep -Seconds ([int][math]::Ceiling($remaining)) }
	$wall = [math]::Max(1.0, ((Get-Date) - $BucketStart).TotalSeconds)

	$stats = [LatencyStats]::Summarize($latencies.ToArray(), $timeouts)
	$uiCpuEnd = Get-ProcessCpuSeconds $UiPid
	$agentCpuEnd = if ($AgentPid) { Get-ProcessCpuSeconds $AgentPid } else { $null }
	$uiCpu = if ($null -ne $uiCpuStart -and $null -ne $uiCpuEnd) { [math]::Round($uiCpuEnd - $uiCpuStart, 2) } else { $null }
	$agentCpu = if ($null -ne $agentCpuStart -and $null -ne $agentCpuEnd) { [math]::Round($agentCpuEnd - $agentCpuStart, 2) } else { $null }
	$frame = $null
	if ($ProbePath -and (Test-Path $ProbePath)) {
		try { $frame = [FramePacingSummary]::Parse((Get-Content -Path $ProbePath -Raw)) } catch { $frame = $null }
	}
	$newLines = $Log.NewLines()
	return [pscustomobject][ordered]@{
		phase          = $Phase
		bucket         = $Bucket
		mode           = $Context.mode
		renderer       = $Context.renderer
		reducedMotion  = $Context.reducedMotion
		widgetWindow   = $Context.widgetWindow
		exePath        = $Context.exePath
		clicks         = $stats.clicks
		timeouts       = $stats.timeouts
		p50Ms          = $stats.p50Ms
		p95Ms          = $stats.p95Ms
		maxMs          = $stats.maxMs
		uiCpuSeconds   = $uiCpu
		uiCpuPercent   = if ($null -ne $uiCpu) { [math]::Round(100.0 * $uiCpu / $wall, 1) } else { $null }
		agentCpuSeconds = $agentCpu
		framesToDate   = if ($frame) { $frame.frames } else { $null }
		frameP95Ms     = if ($frame) { $frame.p95Ms } else { $null }
		frameMaxMs     = if ($frame) { $frame.maxMs } else { $null }
		missedFrames   = if ($frame) { $frame.missedFrames } else { $null }
		logEventLines  = if ($null -ne $newLines) { [LogCounter]::CountMatches($newLines, "(?i)event") } else { $null }
		logToastLines  = if ($null -ne $newLines) { [LogCounter]::CountMatches($newLines, "(?i)toast") } else { $null }
		logDropLines   = if ($null -ne $newLines) { [LogCounter]::CountMatches($newLines, "(?i)drop|queue") } else { $null }
	}
}

function Write-Row($Row) {
	[Logger]::Logger.Log(("{0,-12} bucket={1,-3} clicks={2} timeouts={3}  p50={4}ms p95={5}ms max={6}ms  uiCpu={7}% frameP95={8}ms frameMax={9}ms" -f $Row.phase, $Row.bucket, $Row.clicks, $Row.timeouts, $Row.p50Ms, $Row.p95Ms, $Row.maxMs, $Row.uiCpuPercent, $Row.frameP95Ms, $Row.frameMaxMs), "White")
}

$startTime = Get-Date
$config = $null
$uiProcess = $null
$agentProcess = $null
$freshDir = $null
try {
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - input latency harness", "Cyan")
	[ArcaneUplinkInput.Native]::Init()

	$blocked = [UiLauncher]::Preflight()
	if ($blocked) { [ScriptControl]::StopOnFailure($blocked) }

	$exe = $ExePath
	if (-not $exe) {
		foreach ($candidate in @("target\triage-opt\release\uplink-ui.exe", "target\dev-identity\release\uplink-ui.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $exe = $full; break }
		}
	}
	if (-not $exe -or -not (Test-Path $exe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found. Pass -ExePath, or build the optimised measurement build: cargo build --release -p uplink-app -p uplink-agent --features uplink-app/dev-identity,uplink-agent/dev-identity --config profile.release.lto=false --config profile.release.codegen-units=16 --target-dir target/triage-opt")
	}
	$problem = [DevIdentity]::BinaryProblem($exe, [DevIdentity]::AppId)
	if ($problem) { [ScriptControl]::StopOnFailure($problem) }
	if ($exe -match "\\debug\\") {
		[Logger]::Logger.Log("measuring a debug build - not representative of a release build", "Yellow")
	}
	if (-not $OutputDir) { $OutputDir = Join-Path $repoRoot "target\perf\results" }
	New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
	$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
	$probePath = Join-Path $OutputDir "input-latency-frame-probe-$stamp.json"

	$config = [UiRunConfig]::new()
	$config.BackupAll()
	$existingUi = if (Test-Path $config.Ui.Path) { Get-Content -Path $config.Ui.Path -Raw } else { $null }
	$config.Ui.WriteText([LatencySeed]::UiJson($existingUi, $Renderer, $ReducedMotion))
	$config.Tray.WriteText([UiRunConfig]::TrayJson($false))
	$config.Widgets.WriteText([LatencySeed]::WidgetsJson([bool]$WidgetWindow))

	$environment = @{ UPLINK_FRAME_PROBE = $probePath }
	if ($WarmUp) {
		if (@([DevIdentity]::RunningAgents()).Count -gt 0) {
			[ScriptControl]::StopOnFailure("a development uplink-agent is already running; a fresh-data warm-up needs to start its own agent - stop it first")
		}
		$agentExe = if ($AgentExePath) { $AgentExePath } else { Join-Path (Split-Path -Parent $exe) "uplink-agent.exe" }
		if (-not (Test-Path $agentExe)) {
			[ScriptControl]::StopOnFailure("uplink-agent not found at $agentExe - pass -AgentExePath")
		}
		$problem = [DevIdentity]::BinaryProblem($agentExe, [DevIdentity]::AgentMarker)
		if ($problem) { [ScriptControl]::StopOnFailure($problem) }
		$freshDir = [FreshDataDirectory]::NewPath()
		if (-not [FreshDataDirectory]::IsTemporary($freshDir)) {
			[ScriptControl]::StopOnFailure("refusing to use $freshDir as a fresh data directory: it is not a temporary location")
		}
		New-Item -ItemType Directory -Force -Path $freshDir | Out-Null
		[Logger]::Logger.Log("fresh agent data directory: $freshDir", "DarkGray")
		$endpoint = [DevIdentity]::ScratchEndpoint("perf-latency")
		$environment["ARCANE_UPLINK_ENDPOINT"] = $endpoint
		$agentProcess = [UiLauncher]::Launch($agentExe, @("console", "--privileged", "--endpoint", $endpoint, "--data-dir", $freshDir), @{ ARCANE_UPLINK_DATA_DIR = $freshDir })
		Start-Sleep -Seconds 5
		if ($agentProcess.HasExited) {
			[ScriptControl]::StopOnFailure("uplink-agent exited right after launch (exit code $($agentProcess.ExitCode)) - --privileged needs an elevated shell")
		}
	}

	$uiProcess = [UiLauncher]::Launch($exe, @("--route", "overview"), $environment)
	Start-Sleep -Seconds 3
	if ($uiProcess.HasExited) {
		[ScriptControl]::StopOnFailure("uplink-ui exited right after launch (exit code $($uiProcess.ExitCode))")
	}
	if (-not [UiWindows]::WaitMainVisible($uiProcess.Id, 30)) {
		[ScriptControl]::StopOnFailure("the main window did not appear within 30s")
	}
	$main = [UiWindows]::FindMain($uiProcess.Id)
	$rendererLine = [UiLauncher]::RendererLine()
	$context = @{
		mode          = $Mode
		renderer      = $Renderer
		reducedMotion = $ReducedMotion
		widgetWindow  = [bool]$WidgetWindow
		exePath       = $exe
	}
	[Logger]::Logger.Log("renderer in use: $rendererLine", "DarkGray")
	[Logger]::Logger.Log("renderer=$Renderer motion=$ReducedMotion widget=$([bool]$WidgetWindow) mode=$Mode exe=$exe", "DarkGray")

	$probe = [ClickProbe]::new($main.Handle, $SidebarWidth, $TitleBarHeight, $Threshold)
	$log = [LogCounter]::new([DevIdentity]::LogFile("uplink-ui.log"))
	$titleBar = $Mode -eq "NavPlusTitleBar"
	$agentId = if ($agentProcess) { $agentProcess.Id } else { $null }
	$rows = New-Object System.Collections.Generic.List[object]

	if ($WarmUp) {
		for ($minute = 1; $minute -le $WarmUpMinutes; $minute++) {
			[Logger]::Logger.Log("warm-up minute $minute of $WarmUpMinutes", "Cyan")
			$row = Invoke-Bucket "warm-up" $minute $probe $Clicks $titleBar $uiProcess.Id $agentId $probePath $log $context (Get-Date)
			Write-Row $row
			$rows.Add($row)
		}
		if ($SteadyState) {
			for ($minute = 1; $minute -le $SteadyBuckets; $minute++) {
				[Logger]::Logger.Log("steady-state minute $minute of $SteadyBuckets", "Cyan")
				$row = Invoke-Bucket "steady-state" $minute $probe $Clicks $titleBar $uiProcess.Id $agentId $probePath $log $context (Get-Date)
				Write-Row $row
				$rows.Add($row)
			}
		}
	}
	else {
		$row = Invoke-Bucket "single" 1 $probe $Clicks $titleBar $uiProcess.Id $agentId $probePath $log $context (Get-Date)
		Write-Row $row
		$rows.Add($row)
	}

	$output = [ordered]@{
		harness      = "Measure-InputLatency"
		machine      = [MachineState]::Capture()
		rendererLine = $rendererLine
		threshold    = $Threshold
		dataDir      = if ($freshDir) { "temporary: $freshDir" } else { "existing development data" }
		rows         = $rows.ToArray()
	}
	$outPath = Join-Path $OutputDir "input-latency-$stamp.json"
	$output | ConvertTo-Json -Depth 8 | Set-Content -Path $outPath -Encoding UTF8
	[Logger]::Logger.Log("wrote $outPath", "DarkGray")
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}
finally {
	[UiLauncher]::Stop($uiProcess)
	[UiLauncher]::Stop($agentProcess)
	if ($freshDir -and [FreshDataDirectory]::IsTemporary($freshDir)) {
		Remove-Item -Path $freshDir -Recurse -Force -ErrorAction SilentlyContinue
	}
	if ($config) {
		$config.RestoreAll()
		$restored = $config.AllMatchOriginal()
		[Logger]::Logger.Log("config restored byte-identically: $restored", $(if ($restored) { "DarkGray" } else { "Red" }))
	}
}
[ScriptControl]::StopExecution($startTime)
#endregion Script Execution
