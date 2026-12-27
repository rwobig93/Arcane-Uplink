using module '.\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Measures uplink-agent CPU, RSS and store growth against its resource budgets.

.DESCRIPTION
	Starts uplink-agent in console mode against a scratch data directory, lets
	its collectors reach steady state, then samples the agent process once per
	second for a fixed window and reports CPU as a percentage of one core and
	of the whole machine, peak/mean RSS, and the growth of store.db over the
	run. Each scenario is repeated with an independent agent start so median
	and spread are reported rather than a single reading.

	Machine state (CPU model, core count, elevation, machine-wide CPU during
	the window, top competing processes) is captured into the JSON alongside
	every number, because a measurement taken while cargo is building is not
	a valid measurement - see docs/performance/budget-verification.md.

	Scenarios:
	  idle  - agent running, no IPC client attached, collectors sampling at
	          their defaults (resources 1s, process table 2s, network rollup
	          60s). This is the "agent idle" budget: <=2% CPU, <=80MB RSS.
	  load  - same agent plus generated local load: synthetic process churn
	          (exercises the resources/process-table collector) and loopback
	          TCP traffic. Achieved traffic rate is measured and reported; it
	          is NOT a 1 Gbps test - see .NOTES.

	Unlike scripts/*.ps1's thin `cargo xtask` wrappers (CONTRIBUTING.md), this
	is a standalone measurement script, matching scripts/bench-resources.ps1.

.PARAMETER Scenario
	idle, load, or both (default).

.PARAMETER WindowSeconds
	Length of each sampling window. Default 60.

.PARAMETER WarmupSeconds
	Time after agent start before sampling begins, so first-scan work
	(installs reconcile, first resource samples) is excluded. Default 20.

.PARAMETER Repeats
	Independent agent starts per scenario. Default 3 (median + spread).

.PARAMETER AgentExe
	Path to uplink-agent. Defaults to the debug build.

.PARAMETER ChurnProcesses
	Long-lived synthetic processes spawned in the load scenario. Default 40.

.PARAMETER AttachPid
	Pid of an already running uplink-agent (for example a privileged agent or the
	installed service). The script samples that process and never starts, stops or
	cleans up anything for it; the agent warmup is skipped and store growth is not
	measured because its data directory is unknown. Recorded as `attached = true`
	in the JSON. The agent-start and xtask requirements do not apply.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentPerf.ps1 -Scenario idle -Repeats 5

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-AgentPerf.ps1

	This script always starts the agent as plain `console`
	(PrivilegeMode::Degraded, crates/uplink-agent/src/run.rs), which never
	attempts the Windows network collector's privileged ETW session -
	SourceSelector::initial maps Degraded straight to the connection-table
	source and never requests it. Running this script from an elevated
	shell does NOT change that: the collector's cost is absent from every
	number it produces, elevated or not. The script records elevation state
	in the JSON, but that state does not mean the collector ran - do not
	read any past result as a full-collector number on that basis. Getting
	a full-collector number needs a separately started privileged agent
	(`uplink-agent console --privileged` from a genuinely elevated shell, or the installed service); this script does not start one.
	The 1 Gbps network-attribution budget needs such a privileged agent
	plus iperf3 against a second host and is out of this script's scope.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("idle", "load", "both")]
	[string]$Scenario = "both",

	[Parameter(Mandatory = $false)]
	[ValidateRange(10, 3600)]
	[int]$WindowSeconds = 60,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 600)]
	[int]$WarmupSeconds = 20,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 3,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$AgentExe,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 500)]
	[int]$ChurnProcesses = 40,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 4194304)]
	[int]$AttachPid
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - agent performance budget harness", "Cyan")

	if ($AttachPid) {
		if (-not (Get-Process -Id $AttachPid -ErrorAction SilentlyContinue)) {
			[ScriptControl]::StopOnFailure("no process with PID $AttachPid to attach to")
		}
		[Logger]::Logger.Log("attaching to PID $AttachPid - sampling only, the process is never started or stopped", "Yellow")
	}

	if (-not $AttachPid -and -not $AgentExe) {
		$AgentExe = Join-Path $repoRoot "target\debug\uplink-agent.exe"
	}
	if (-not $AttachPid -and -not (Test-Path $AgentExe)) {
		[ScriptControl]::StopOnFailure("uplink-agent not found at '$AgentExe'. Build it first: cargo build -p uplink-agent")
	}
	if (-not $AttachPid) {
		$problem = [DevIdentity]::BinaryProblem($AgentExe, [DevIdentity]::AgentMarker)
		if ($problem) { [ScriptControl]::StopOnFailure($problem) }
	}

	# DB-growth measurement needs `cargo xtask checkpoint-db` (WAL-aware -
	# see AgentHarness.CheckpointStats below), not a raw file-size read.
	$xtaskExe = Join-Path $repoRoot "target\debug\xtask.exe"
	if (-not $AttachPid -and -not (Test-Path $xtaskExe)) {
		[Logger]::Logger.Log("building cargo xtask (needed for WAL-aware DB-growth measurement)...", "DarkGray")
		& cargo build -p xtask --manifest-path (Join-Path $repoRoot "Cargo.toml") 2>&1 | Out-Null
	}
	if (-not $AttachPid -and -not (Test-Path $xtaskExe)) {
		[ScriptControl]::StopOnFailure("cargo xtask not found at '$xtaskExe' after build")
	}

	$machine = [MachineState]::Capture()
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores, elevated=$($machine.elevated)", "DarkGray")
	if (-not $machine.elevated) {
		[Logger]::Logger.Log("NOT elevated - the Windows ETW network collector will report Unavailable; numbers exclude it.", "Red")
	}

	$scenarios = if ($Scenario -eq "both") { @("idle", "load") } else { @($Scenario) }
	$report = [BudgetReport]::new($repoRoot, $machine)
	$report.Attached = [bool]$AttachPid

	foreach ($name in $scenarios) {
		[Logger]::Logger.Log("", "DarkGray")
		[Logger]::Logger.Log("=== scenario: $name ($Repeats repeats x ${WindowSeconds}s) ===", "Cyan")
		for ($i = 1; $i -le $Repeats; $i++) {
			if ($AttachPid) {
				[Logger]::Logger.Log("run $i/$Repeats - sampling attached PID $AttachPid", "DarkGray")
				$harness = $null
				$samplePid = $AttachPid
			}
			else {
				[Logger]::Logger.Log("run $i/$Repeats - starting agent", "DarkGray")
				$harness = [AgentHarness]::new($AgentExe, $repoRoot, $xtaskExe)
				if (-not $harness.Start()) {
					[ScriptControl]::StopOnFailure("agent failed to start (run $i, scenario $name)")
				}
				$samplePid = $harness.Process.Id
			}

			$load = $null
			if ($name -eq "load") {
				$load = [LoadGenerator]::new($ChurnProcesses)
				$load.Start()
			}

			if ($harness) {
				[Logger]::Logger.LogLoading("warmup ${WarmupSeconds}s", $WarmupSeconds)
				$dbBefore = $harness.CheckpointStats()
			}
			$sampler = [ProcessSampler]::new($samplePid)
			$result = $sampler.SampleWindow($WindowSeconds)
			if (-not $result) {
				[ScriptControl]::StopOnFailure("sampling failed (run $i, scenario $name) - the process likely exited")
			}
			$result.attached = [bool]$AttachPid

			if ($load) {
				$result.loadMbPerSec = $load.AchievedMbPerSec()
				$result.loadProcesses = $load.RunningCount()
				$load.Stop()
			}
			if ($harness) {
				$result.collectorsUnavailable = $harness.UnavailableCollectors()
			# Stop the process (flushing its final write batch) before the
			# "after" checkpoint, and read the data dir before it is
			# deleted - a prior version of this harness deleted the data
			# dir in Stop() before growth could be confirmed at all.
				$harness.StopProcess()
				$dbAfter = $harness.CheckpointStats()
				$harness.Cleanup()

				$result.dbGrowthBytes = $dbAfter.totalBytes - $dbBefore.totalBytes
				$result.dbGrowthSamplesRaw = $dbAfter.samplesRaw - $dbBefore.samplesRaw
				$result.dbBytesPerHour = if ($result.wallSeconds -gt 0) { [math]::Round(($result.dbGrowthBytes / $result.wallSeconds) * 3600, 0) } else { 0 }
			}

			$report.Add($name, $result)
			$dbNote = if ($AttachPid) { "store growth not measured when attached" } else { "db +{0} KB (+{1} samples_raw rows)" -f [math]::Round($result.dbGrowthBytes / 1KB, 1), $result.dbGrowthSamplesRaw }
			[Logger]::Logger.Log(("run {0}: {1}% of one core, RSS peak {2} MB, {3}" -f $i, $result.cpuPercentOfOneCore, $result.peakRssMb, $dbNote), "Green")
		}
	}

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

	[void] LogLoading([string]$message, [int]$seconds) {
		Write-Host "$message ..." -ForegroundColor DarkGray
		Start-Sleep -Seconds $seconds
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
		$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
		return @{
			hostname      = $env:COMPUTERNAME
			os            = $os.Caption + " " + $os.Version
			cpuModel      = $cpu.Name.Trim()
			physicalCores = $cpu.NumberOfCores
			logicalCores  = $cpu.NumberOfLogicalProcessors
			totalRamGb    = [math]::Round((Get-CimInstance Win32_PhysicalMemory | Measure-Object Capacity -Sum).Sum / 1GB, 0)
			elevated      = $elevated
			capturedAtIso = (Get-Date).ToUniversalTime().ToString("o")
		}
	}

	# Processes using meaningful CPU during the window - proves idle vs loaded.
	static [array] TopProcesses([int]$count) {
		return Get-Process |
			Sort-Object CPU -Descending |
			Select-Object -First $count |
			ForEach-Object { @{ name = $_.ProcessName; cpuSeconds = [math]::Round($_.CPU, 1) } }
	}
}

class ProcessSampler {
	[int]$ProcessId

	ProcessSampler([int]$processId) {
		$this.ProcessId = $processId
	}

	# Samples once per second: agent CPU time delta, agent RSS, and the
	# machine-wide CPU so the surrounding load is recorded with the number.
	[psobject] SampleWindow([int]$seconds) {
		try {
			$proc = Get-Process -Id $this.ProcessId -ErrorAction Stop
			$cpuStart = $proc.CPU
			$wallStart = Get-Date

			$rssSamples = New-Object System.Collections.Generic.List[double]
			$machineCpuSamples = New-Object System.Collections.Generic.List[double]

			for ($t = 0; $t -lt $seconds; $t++) {
				Start-Sleep -Seconds 1
				$proc = Get-Process -Id $this.ProcessId -ErrorAction SilentlyContinue
				if (-not $proc) { break }
				$rssSamples.Add($proc.WorkingSet64 / 1MB)
				$machineCpu = (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction SilentlyContinue).PercentProcessorTime
				if ($null -ne $machineCpu) { $machineCpuSamples.Add([double]$machineCpu) }
			}

			$proc = Get-Process -Id $this.ProcessId -ErrorAction Stop
			$cpuEnd = $proc.CPU
			$wallSeconds = ((Get-Date) - $wallStart).TotalSeconds
			$cpuSeconds = $cpuEnd - $cpuStart
			$logicalCores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors

			return [pscustomobject]@{
				wallSeconds            = [math]::Round($wallSeconds, 2)
				cpuSeconds             = [math]::Round($cpuSeconds, 3)
				cpuPercentOfOneCore    = [math]::Round(($cpuSeconds / $wallSeconds) * 100, 3)
				cpuPercentOfMachine    = [math]::Round((($cpuSeconds / $wallSeconds) * 100) / $logicalCores, 4)
				peakRssMb              = [math]::Round(($rssSamples | Measure-Object -Maximum).Maximum, 1)
				meanRssMb              = [math]::Round(($rssSamples | Measure-Object -Average).Average, 1)
				machineCpuMeanPercent  = if ($machineCpuSamples.Count) { [math]::Round(($machineCpuSamples | Measure-Object -Average).Average, 1) } else { $null }
				machineCpuMaxPercent   = if ($machineCpuSamples.Count) { [math]::Round(($machineCpuSamples | Measure-Object -Maximum).Maximum, 1) } else { $null }
				topProcesses           = [MachineState]::TopProcesses(5)
				loadMbPerSec           = $null
				loadProcesses          = 0
				dbGrowthBytes          = 0
				dbGrowthSamplesRaw     = 0
				dbBytesPerHour         = 0
				attached               = $false
				collectorsUnavailable  = @()
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
	}
}

class AgentHarness {
	[string]$Exe
	[string]$DataDir
	[string]$LogDir
	[string]$Endpoint
	[string]$XtaskExe
	[System.Diagnostics.Process]$Process

	AgentHarness([string]$exe, [string]$repoRoot, [string]$xtaskExe) {
		$this.Exe = $exe
		$this.XtaskExe = $xtaskExe
		$stamp = [guid]::NewGuid().ToString("N").Substring(0, 8)
		$this.DataDir = Join-Path $repoRoot "target\perf\data-$stamp"
		$this.LogDir = Join-Path $this.DataDir "logs"
		# Windows requires a full named-pipe path, not a bare name - a bare
		# name fails the bind with os error 123. Mirrors Endpoint::unique in
		# crates/uplink-proto/src/transport/mod.rs:60.
		$this.Endpoint = "\\.\pipe\arcane-uplink-perf-$stamp"
	}

	[bool] Start() {
		try {
			New-Item -ItemType Directory -Force -Path $this.DataDir | Out-Null
			New-Item -ItemType Directory -Force -Path $this.LogDir | Out-Null
			$agentArgs = @(
				"console",
				"--endpoint", $this.Endpoint,
				"--data-dir", $this.DataDir,
				"--log-dir", $this.LogDir,
				"--log-level", "info"
			)
			$this.Process = Start-Process -FilePath $this.Exe -ArgumentList $agentArgs -PassThru -WindowStyle Hidden
			Start-Sleep -Seconds 3
			return -not $this.Process.HasExited
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	# WAL-aware DB-growth reading: SQLite in WAL mode preallocates and
	# recycles the `-wal` sidecar, so a raw file-size delta (or a read of
	# store.db alone, leaving `-wal` behind) is not a valid measurement of
	# what has actually landed. `cargo xtask
	# checkpoint-db` runs `PRAGMA wal_checkpoint(TRUNCATE)` first (the same
	# technique uplink-store's own retention job uses to make its on-disk
	# size checks meaningful), then reports byte and row-count totals.
	[hashtable] CheckpointStats() {
		try {
			$dbPath = Join-Path $this.DataDir "store.db"
			if (-not (Test-Path $dbPath)) {
				return @{ totalBytes = 0; samplesRaw = 0; seriesMetadata = 0 }
			}
			$json = & $this.XtaskExe checkpoint-db $dbPath 2>$null
			$stats = $json | Select-Object -Last 1 | ConvertFrom-Json
			return @{
				totalBytes     = [long]$stats.totalBytes
				samplesRaw     = [long]$stats.samplesRaw
				seriesMetadata = [long]$stats.seriesMetadata
			}
		}
		catch {
			[Logger]::Logger.Log("checkpoint-db failed: $($PSItem.ToString())", "Red")
			return @{ totalBytes = 0; samplesRaw = 0; seriesMetadata = 0 }
		}
	}

	# Collector health is only observable from the agent log without an IPC
	# client, so unavailable collectors are scraped from it and reported
	# with the run rather than silently ignored.
	[array] UnavailableCollectors() {
		try {
			$names = @()
			Get-ChildItem -Path $this.LogDir -Filter "*.log*" -ErrorAction SilentlyContinue | ForEach-Object {
				Select-String -Path $_.FullName -Pattern "Unavailable|failed to start|requires Administrator" -ErrorAction SilentlyContinue |
					ForEach-Object { $names += $_.Line.Trim() }
			}
			return ($names | Select-Object -Unique -First 10)
		}
		catch {
			return @()
		}
	}

	# Stops the agent process only. Split from Cleanup() so the data dir
	# still exists when the caller takes its "after" measurement - a prior
	# version of this method deleted the data dir immediately here, before
	# growth could be confirmed at all.
	[void] StopProcess() {
		try {
			if ($this.Process -and -not $this.Process.HasExited) {
				Stop-Process -Id $this.Process.Id -Force -ErrorAction SilentlyContinue
				$this.Process.WaitForExit(10000) | Out-Null
			}
			Start-Sleep -Milliseconds 500
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
	}

	# Deletes the scratch data dir. Call only after every measurement that
	# needs it has already been read.
	[void] Cleanup() {
		try {
			Remove-Item -Path $this.DataDir -Recurse -Force -ErrorAction SilentlyContinue
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
	}
}

class LoadGenerator {
	[int]$ChurnCount
	[System.Collections.Generic.List[int]]$Pids
	[object]$TrafficJob

	LoadGenerator([int]$churnCount) {
		$this.ChurnCount = $churnCount
		$this.Pids = New-Object System.Collections.Generic.List[int]
	}

	# Long-lived synthetic processes (process-table pressure for the
	# resources collector) plus a loopback TCP transfer. The achieved
	# transfer rate is measured, never assumed.
	[void] Start() {
		try {
			# `timeout` needs a console and exits immediately when started
			# hidden, which silently produced zero live processes; `ping -n`
			# against loopback keeps a real process alive without one.
			for ($i = 0; $i -lt $this.ChurnCount; $i++) {
				$p = Start-Process -FilePath "ping.exe" -ArgumentList "-n", "3600", "127.0.0.1" -PassThru -WindowStyle Hidden
				$this.Pids.Add($p.Id)
			}
			$this.TrafficJob = Start-Job -ScriptBlock {
				$listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
				$listener.Start()
				$port = $listener.LocalEndpoint.Port
				$client = [System.Net.Sockets.TcpClient]::new()
				$client.Connect([System.Net.IPAddress]::Loopback, $port)
				$server = $listener.AcceptTcpClient()
				$send = $client.GetStream()
				$recv = $server.GetStream()
				$buffer = New-Object byte[] 65536
				$sink = New-Object byte[] 65536
				$total = 0L
				$sw = [System.Diagnostics.Stopwatch]::StartNew()
				while ($sw.Elapsed.TotalSeconds -lt 600) {
					$send.Write($buffer, 0, $buffer.Length)
					$read = $recv.Read($sink, 0, $sink.Length)
					$total += $read
				}
				$client.Close(); $server.Close(); $listener.Stop()
				[pscustomobject]@{ bytes = $total; seconds = $sw.Elapsed.TotalSeconds }
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
	}

	[int] RunningCount() {
		$alive = 0
		foreach ($processId in $this.Pids) {
			if (Get-Process -Id $processId -ErrorAction SilentlyContinue) { $alive++ }
		}
		return $alive
	}

	[object] AchievedMbPerSec() {
		try {
			if (-not $this.TrafficJob) { return $null }
			$partial = Receive-Job -Job $this.TrafficJob -Keep -ErrorAction SilentlyContinue
			if ($partial -and $partial.seconds -gt 0) {
				return [math]::Round(($partial.bytes / 1MB) / $partial.seconds, 1)
			}
			return "in-flight (job still running; loopback transfer active)"
		}
		catch {
			return $null
		}
	}

	[void] Stop() {
		try {
			foreach ($processId in $this.Pids) {
				Stop-Process -Id $processId -Force -ErrorAction SilentlyContinue
			}
			$this.Pids.Clear()
			if ($this.TrafficJob) {
				Stop-Job -Job $this.TrafficJob -ErrorAction SilentlyContinue
				Remove-Job -Job $this.TrafficJob -Force -ErrorAction SilentlyContinue
				$this.TrafficJob = $null
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
	}
}

class BudgetReport {
	[string]$RepoRoot
	[hashtable]$Machine
	[hashtable]$Runs
	[bool]$Attached

	BudgetReport([string]$repoRoot, [hashtable]$machine) {
		$this.RepoRoot = $repoRoot
		$this.Machine = $machine
		$this.Runs = @{}
	}

	[void] Add([string]$scenario, [psobject]$result) {
		if (-not $this.Runs.ContainsKey($scenario)) {
			$this.Runs[$scenario] = New-Object System.Collections.Generic.List[psobject]
		}
		$this.Runs[$scenario].Add($result)
	}

	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	[void] Print() {
		[Logger]::Logger.LogDisplay("Results (budget: idle <=2% CPU of one core, <=80MB RSS)", "Cyan")
		foreach ($scenario in $this.Runs.Keys) {
			$scenarioRuns = $this.Runs[$scenario]
			$cpu = [BudgetReport]::Median([double[]]($scenarioRuns | ForEach-Object { $_.cpuPercentOfOneCore }))
			$rss = [BudgetReport]::Median([double[]]($scenarioRuns | ForEach-Object { $_.peakRssMb }))
			$cpuMin = ($scenarioRuns | Measure-Object cpuPercentOfOneCore -Minimum).Minimum
			$cpuMax = ($scenarioRuns | Measure-Object cpuPercentOfOneCore -Maximum).Maximum
			$rssMin = ($scenarioRuns | Measure-Object peakRssMb -Minimum).Minimum
			$rssMax = ($scenarioRuns | Measure-Object peakRssMb -Maximum).Maximum
			$dbPerHour = [BudgetReport]::Median([double[]]($scenarioRuns | ForEach-Object { $_.dbBytesPerHour }))
			$dbRows = [BudgetReport]::Median([double[]]($scenarioRuns | ForEach-Object { $_.dbGrowthSamplesRaw }))
			[Logger]::Logger.Log("$scenario : CPU median $cpu% of one core (spread $cpuMin-$cpuMax), peak RSS median $rss MB (spread $rssMin-$rssMax), store growth median $([math]::Round($dbPerHour/1KB,1)) KB/h ($dbRows samples_raw rows/run)", "Green")
		}
	}

	[string] Save() {
		$outDir = Join-Path $this.RepoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $outDir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$path = Join-Path $outDir "agent-perf-$stamp.json"
		$payload = @{
			machine   = $this.Machine
			attached  = $this.Attached
			scenarios = @{}
		}
		foreach ($scenario in $this.Runs.Keys) {
			$payload.scenarios[$scenario] = $this.Runs[$scenario]
		}
		$payload | ConvertTo-Json -Depth 8 | Set-Content -Path $path -Encoding UTF8
		return $path
	}
}

#endregion Classes
