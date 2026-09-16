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

class Logger {
	static [Logger]$Logger = [Logger]::new()

	[void] Log([string]$message, [string]$color) {
		Write-Host $message -ForegroundColor $color
	}

	[void] LogDisplay([string]$message, [string]$color) {
		Write-Host ""
		Write-Host $message -ForegroundColor $color
	}
}

class ScriptControl {
	static [void] StopExecution([datetime]$startTime) {
		$elapsed = [math]::Round(((Get-Date) - $startTime).TotalSeconds, 1)
		[Logger]::Logger.LogDisplay("Completed in ${elapsed}s", "Green")
		Exit 0
	}

	static [void] StopOnFailure([string]$message) {
		[Logger]::Logger.LogDisplay("FAILURE: $message", "Red")
		Exit 1
	}
}

class MachineState {
	static [hashtable] Capture() {
		$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
		$os = Get-CimInstance Win32_OperatingSystem
		$gpu = Get-CimInstance Win32_VideoController | Select-Object -First 1
		return @{
			hostname      = $env:COMPUTERNAME
			os            = $os.Caption + " " + $os.Version
			cpuModel      = $cpu.Name.Trim()
			logicalCores  = $cpu.NumberOfLogicalProcessors
			gpu           = $gpu.Name
			displayMode   = "$($gpu.CurrentHorizontalResolution)x$($gpu.CurrentVerticalResolution)"
			capturedAtIso = (Get-Date).ToUniversalTime().ToString("o")
		}
	}

	static [array] TopProcesses([int]$count) {
		return Get-Process |
			Sort-Object CPU -Descending |
			Select-Object -First $count |
			ForEach-Object { @{ name = $_.ProcessName; cpuSeconds = [math]::Round($_.CPU, 1) } }
	}
}

class UiProcessSampler {
	# Bundle identifier from ui/src-tauri/tauri.conf.json - WebView2 puts it
	# on each subprocess command line, which is how they are attributed to
	# this app rather than to any other WebView2 host on the machine.
	static [string]$Identifier = "dev.arcaneuplink.app"
	static [string[]]$HostNames = @("Arcane Uplink", "uplink-ui")

	[int]$HostProcessId
	[int[]]$WebViewProcessIds

	[bool] Discover() {
		try {
			$hostProc = Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue |
				Sort-Object StartTime |
				Select-Object -First 1
			if (-not $hostProc) { return $false }
			$this.HostProcessId = $hostProc.Id
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	[int[]] FindWebViewProcessIds() {
		$idFilter = [UiProcessSampler]::Identifier
		return @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
			Where-Object { $_.CommandLine -like "*$idFilter*" } |
			ForEach-Object { $_.ProcessId })
	}

	[double] TotalCpuSeconds() {
		$total = 0.0
		$all = @($this.HostProcessId) + $this.WebViewProcessIds
		foreach ($processId in $all) {
			$p = Get-Process -Id $processId -ErrorAction SilentlyContinue
			if ($p) { $total += $p.CPU }
		}
		return $total
	}

	[double] TotalRssMb() {
		$total = 0.0
		$all = @($this.HostProcessId) + $this.WebViewProcessIds
		foreach ($processId in $all) {
			$p = Get-Process -Id $processId -ErrorAction SilentlyContinue
			if ($p) { $total += $p.WorkingSet64 / 1MB }
		}
		return $total
	}

	[psobject] SampleWindow([int]$seconds) {
		try {
			# Re-discover: WebView2 spawns/retires subprocesses over time, so
			# a PID list captured once would drift out of date mid-run.
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			$cpuStart = $this.TotalCpuSeconds()
			$wallStart = Get-Date

			$rssSamples = New-Object System.Collections.Generic.List[double]
			$hostRssSamples = New-Object System.Collections.Generic.List[double]

			for ($t = 0; $t -lt $seconds; $t++) {
				Start-Sleep -Seconds 1
				$this.WebViewProcessIds = $this.FindWebViewProcessIds()
				$rssSamples.Add($this.TotalRssMb())
				$hostProc = Get-Process -Id $this.HostProcessId -ErrorAction SilentlyContinue
				if (-not $hostProc) { return $null }
				$hostRssSamples.Add($hostProc.WorkingSet64 / 1MB)
			}

			$cpuEnd = $this.TotalCpuSeconds()
			$wallSeconds = ((Get-Date) - $wallStart).TotalSeconds
			$cpuSeconds = $cpuEnd - $cpuStart
			$logicalCores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors

			return [pscustomobject]@{
				wallSeconds         = [math]::Round($wallSeconds, 2)
				cpuSeconds          = [math]::Round($cpuSeconds, 3)
				cpuPercentOfOneCore = [math]::Round(($cpuSeconds / $wallSeconds) * 100, 2)
				cpuPercentOfMachine = [math]::Round((($cpuSeconds / $wallSeconds) * 100) / $logicalCores, 3)
				peakTotalRssMb      = [math]::Round(($rssSamples | Measure-Object -Maximum).Maximum, 1)
				meanTotalRssMb      = [math]::Round(($rssSamples | Measure-Object -Average).Average, 1)
				peakHostRssMb       = [math]::Round(($hostRssSamples | Measure-Object -Maximum).Maximum, 1)
				webviewProcessCount = $this.WebViewProcessIds.Count
				topProcesses        = [MachineState]::TopProcesses(5)
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
	}
}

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
