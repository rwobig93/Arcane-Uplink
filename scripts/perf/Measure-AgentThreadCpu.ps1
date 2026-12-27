using module '.\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Decomposes uplink-agent idle CPU by OS thread, to attribute the agent-idle
	budget's cost without adding any instrumentation to the agent
	itself.

.DESCRIPTION
	Measure-AgentPerf.ps1 reports only the process-wide CPU total. This
	script starts the same idle scenario and additionally snapshots every
	thread's cumulative `TotalProcessorTime` (System.Diagnostics.ProcessThread,
	no elevation needed - unlike ETW/WPR CPU sampling, which needs
	SeSystemProfilePrivilege and failed unelevated when tried for this item)
	at the start and end of the sampling window, then reports each thread's
	CPU-seconds delta.

	This cannot name a thread after the async task it happened to run - tokio's
	multi-thread scheduler work-steals across a shared worker pool, and
	`Builder::thread_name` in crates/uplink-agent/src/run.rs gives every
	worker and every `spawn_blocking` thread the same OS thread name
	("uplink-agent"). What it CAN show, without guessing, is the actual shape
	of where CPU-seconds landed: concentrated in one or two threads (consistent
	with the two known `spawn_blocking` OS-read call sites - the resources
	sampler and the Windows network connection-table scan, both once per
	second) versus spread thin across many (consistent with async-only
	per-tick work - rollup, retention, alerts fan-in, timers). Cross-reference
	the thread count against the source before drawing conclusions.

.PARAMETER WindowSeconds
	Length of the sampling window. Default 60.

.PARAMETER WarmupSeconds
	Time after agent start before sampling begins. Default 20.

.PARAMETER Repeats
	Independent agent starts. Default 3 (median + spread of the process
	total; per-thread breakdown is reported for every run since thread IDs
	are not stable across runs).

.PARAMETER AgentExe
	Path to uplink-agent. Defaults to the release build.

.PARAMETER TopThreads
	How many of the highest-CPU threads to print per run. Default 8.

.PARAMETER AttachPid
	Pid of an already running uplink-agent (for example a privileged agent). The
	script samples that process and never starts or stops it; the warmup is skipped
	and every repeat is a fresh window on the same process. Recorded as
	`attached = true` in the JSON.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-AgentThreadCpu.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-AgentThreadCpu.ps1

	Run this only when no cargo/rustc/link/clippy-driver process is running
	for the whole window - a concurrent build steals scheduler time from the
	agent's threads and the reading is not valid. This script does not watch
	for that itself; pair it with an external watcher, as
	docs/performance/budget-verification.md's method requires.
#>
[CmdletBinding()]
param(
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
	[ValidateRange(1, 32)]
	[int]$TopThreads = 8,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 4194304)]
	[int]$AttachPid
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	Write-Host "Arcane Uplink - agent idle CPU thread decomposition" -ForegroundColor Cyan

	if ($AttachPid) {
		if (-not (Get-Process -Id $AttachPid -ErrorAction SilentlyContinue)) {
			Write-Host "FAILURE: no process with PID $AttachPid to attach to" -ForegroundColor Red
			Exit 1
		}
		Write-Host "attaching to PID $AttachPid - sampling only, the process is never started or stopped" -ForegroundColor Yellow
	}

	if (-not $AttachPid -and -not $AgentExe) {
		$AgentExe = Join-Path $repoRoot "target\dev-identity\release\uplink-agent.exe"
	}
	if (-not $AttachPid -and -not (Test-Path $AgentExe)) {
		Write-Host "FAILURE: uplink-agent not found at '$AgentExe'. Build it first: $([DevIdentity]::BuildCommand)" -ForegroundColor Red
		Exit 1
	}
	if (-not $AttachPid) {
		$problem = [DevIdentity]::BinaryProblem($AgentExe, [DevIdentity]::AgentMarker)
		if ($problem) {
			Write-Host "FAILURE: $problem" -ForegroundColor Red
			Exit 1
		}
	}

	$results = New-Object System.Collections.Generic.List[psobject]

	for ($i = 1; $i -le $Repeats; $i++) {
		Write-Host ""
		Write-Host "=== run $i/$Repeats ===" -ForegroundColor Cyan
		if ($AttachPid) {
			$harness = $null
			$samplePid = $AttachPid
		}
		else {
			$harness = [ThreadCpuHarness]::new($AgentExe, $repoRoot)
			if (-not $harness.Start()) {
				Write-Host "FAILURE: agent failed to start (run $i)" -ForegroundColor Red
			Exit 1
			}

			Write-Host "warmup ${WarmupSeconds}s ..." -ForegroundColor DarkGray
			Start-Sleep -Seconds $WarmupSeconds
			$samplePid = $harness.Process.Id
		}

		$sampler = [ThreadSampler]::new($samplePid)
		$result = $sampler.SampleWindow($WindowSeconds, $TopThreads)
		if ($harness) {
			$harness.StopProcess()
			$harness.Cleanup()
		}

		if ($null -eq $result) {
			Write-Host "FAILURE: sampling window failed (run $i) - process likely exited" -ForegroundColor Red
			Exit 1
		}

		Write-Host ("run {0}: process total {1:N3}s CPU over {2:N1}s wall ({3:N3}% of one core), {4} threads seen, {5} threads did >=1ms" -f `
				$i, $result.totalCpuSeconds, $result.wallSeconds, $result.cpuPercentOfOneCore, $result.threadsSeen, $result.threadsActive) -ForegroundColor Green
		foreach ($t in $result.topThreads) {
			Write-Host ("    thread {0,6}: {1,8:N4}s ({2,6:N2}% of process total){3}" -f `
					$t.threadId, $t.cpuSeconds, $t.shareOfTotalPercent, $(if ($t.transient) { "  [seen only at end - pool thread spun up mid-window]" } else { "" })) -ForegroundColor DarkGray
		}

		$result | Add-Member -MemberType NoteProperty -Name attached -Value ([bool]$AttachPid)
		$results.Add($result)
	}

	Write-Host ""
	Write-Host "Summary (median across $Repeats runs)" -ForegroundColor Cyan
	$cpuMedian = [ThreadCpuStats]::Median([double[]]($results | ForEach-Object { $_.cpuPercentOfOneCore }))
	$topThreadShareMedian = [ThreadCpuStats]::Median([double[]]($results | ForEach-Object { $_.topThreads[0].shareOfTotalPercent }))
	Write-Host ("process CPU median {0:N3}% of one core; single hottest thread carries a median {1:N1}% of the process total" -f $cpuMedian, $topThreadShareMedian) -ForegroundColor Green

	$outDir = Join-Path $repoRoot "target\perf\results"
	New-Item -ItemType Directory -Force -Path $outDir | Out-Null
	$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
	$jsonPath = Join-Path $outDir "agent-thread-cpu-$stamp.json"
	@{ attached = [bool]$AttachPid; windowSeconds = $WindowSeconds; warmupSeconds = $WarmupSeconds; runs = $results } | ConvertTo-Json -Depth 8 | Set-Content -Path $jsonPath -Encoding UTF8
	Write-Host "JSON written to $jsonPath" -ForegroundColor Green

	$elapsed = [math]::Round(((Get-Date) - $startTime).TotalSeconds, 1)
	Write-Host ""
	Write-Host "Completed in ${elapsed}s" -ForegroundColor Green
	Exit 0
}
catch {
	Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}

#endregion Script Execution

#region Classes

# Minimal console-mode harness, scoped to this script only - deliberately not
# shared with Measure-AgentPerf.ps1's AgentHarness (that file executes its
# own top-level run on load, so dot-sourcing it here would start a second
# measurement run rather than reuse the class).
class ThreadCpuHarness {
	[string]$Exe
	[string]$DataDir
	[string]$LogDir
	[string]$Endpoint
	[System.Diagnostics.Process]$Process

	ThreadCpuHarness([string]$exe, [string]$repoRoot) {
		$this.Exe = $exe
		$stamp = [guid]::NewGuid().ToString("N").Substring(0, 8)
		$this.DataDir = Join-Path $repoRoot "target\perf\data-threadcpu-$stamp"
		$this.LogDir = Join-Path $this.DataDir "logs"
		$this.Endpoint = "\\.\pipe\arcane-uplink-perf-threadcpu-$stamp"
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
			Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
			return $false
		}
	}

	[void] StopProcess() {
		try {
			if ($this.Process -and -not $this.Process.HasExited) {
				Stop-Process -Id $this.Process.Id -Force -ErrorAction SilentlyContinue
				$this.Process.WaitForExit(10000) | Out-Null
			}
		}
		catch {
			Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
		}
	}

	[void] Cleanup() {
		try {
			Remove-Item -Path $this.DataDir -Recurse -Force -ErrorAction SilentlyContinue
		}
		catch {
			Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
		}
	}
}

class ThreadCpuStats {
	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}
}

class ThreadSampler {
	[int]$ProcessId

	ThreadSampler([int]$processId) {
		$this.ProcessId = $processId
	}

	# Snapshots every live thread's cumulative TotalProcessorTime (a
	# monotonically increasing counter the OS scheduler maintains per thread,
	# readable without elevation via System.Diagnostics.ProcessThread), once
	# before and once after the window, then diffs by thread Id. Threads that
	# exit mid-window (tokio's blocking pool recycles idle threads after a
	# keep-alive) are excluded from the "after" set and therefore undercount
	# slightly - noted in threadsSeen vs threadsActive rather than hidden.
	[psobject] SampleWindow([int]$seconds, [int]$topN) {
		try {
			$proc = Get-Process -Id $this.ProcessId -ErrorAction Stop
			$before = @{}
			foreach ($t in $proc.Threads) {
				try { $before[[int]$t.Id] = $t.TotalProcessorTime.TotalSeconds } catch {}
			}
			$wallStart = Get-Date

			Start-Sleep -Seconds $seconds

			$proc = Get-Process -Id $this.ProcessId -ErrorAction SilentlyContinue
			if (-not $proc) { return $null }
			$wallSeconds = ((Get-Date) - $wallStart).TotalSeconds

			$after = @{}
			foreach ($t in $proc.Threads) {
				try { $after[[int]$t.Id] = $t.TotalProcessorTime.TotalSeconds } catch {}
			}

			$deltas = New-Object System.Collections.Generic.List[psobject]
			foreach ($id in $after.Keys) {
				$startCpu = if ($before.ContainsKey($id)) { $before[$id] } else { 0.0 }
				$delta = $after[$id] - $startCpu
				if ($delta -lt 0) { $delta = $after[$id] } # thread Id reused after exit; treat as new
				$deltas.Add([pscustomobject]@{
						threadId  = $id
						cpuSeconds = [math]::Round($delta, 4)
						transient = -not $before.ContainsKey($id)
					})
			}

			$totalCpu = ($deltas | Measure-Object cpuSeconds -Sum).Sum
			foreach ($d in $deltas) {
				$d | Add-Member -MemberType NoteProperty -Name shareOfTotalPercent -Value $(if ($totalCpu -gt 0) { [math]::Round(($d.cpuSeconds / $totalCpu) * 100, 2) } else { 0 })
			}
			$top = $deltas | Sort-Object cpuSeconds -Descending | Select-Object -First $topN
			$activeCount = ($deltas | Where-Object { $_.cpuSeconds -ge 0.001 }).Count

			return [pscustomobject]@{
				wallSeconds         = [math]::Round($wallSeconds, 2)
				totalCpuSeconds     = [math]::Round($totalCpu, 4)
				cpuPercentOfOneCore = [math]::Round(($totalCpu / $wallSeconds) * 100, 3)
				threadsSeen         = $after.Keys.Count
				threadsActive       = $activeCount
				topThreads          = $top
			}
		}
		catch {
			Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
			return $null
		}
	}
}

#endregion Classes
