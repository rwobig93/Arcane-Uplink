using module ".\PerfCommon.psm1"

<#
.SYNOPSIS
	Measures the disk scanner - the parallel walker and the NTFS MFT reader -
	against its budgets: throughput, retained and peak memory, cancel latency
	and, for the MFT source, read time, reader memory and parity with the
	walker.

.DESCRIPTION
	Builds `crates/uplink-osops/examples/diskscan_bench.rs` in release, then:

	- Walker (default): generates a synthetic tree under
	  target/perf/diskscan-tree/ if missing (or scans -Root), runs three warm
	  scans plus one cancel run, and reports median and spread.
	- Mft (-Source Mft -Volume C): refuses to start unless the console is
	  elevated, runs the MFT source three times on the volume (the first with
	  -parity, which also walks the same volume) and records walker and MFT
	  results side by side.

	Writes target/perf/results/diskscan-<timestamp>.json and prints one
	pass/fail line per budget metric. Exits non-zero when a budget is missed,
	naming the metric. A cargo or rustc process running during the runs
	invalidates them, so the script refuses to measure while one is running.

	Windows walker runs are warm only: the walker reads through the file
	system cache, and a cold cache is not reproducible without a reboot.

.PARAMETER Source
	Walker or Mft. Default Walker.

.PARAMETER Volume
	Drive letter for -Source Mft.

.PARAMETER Root
	Folders to scan with the walker instead of the synthetic tree.

.PARAMETER Entries
	Size of the synthetic tree. Default 1000000.

.PARAMETER Runs
	Measured runs. Default 3.

.PARAMETER CancelAfterMs
	When the cancel run cancels. Default 500.

.PARAMETER SkipBuild
	Use the already built example.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-DiskScan.ps1

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-DiskScan.ps1 -Source Mft -Volume C

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-DiskScan.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("Walker", "Mft")]
	[string]$Source = "Walker",

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^[A-Za-z]:?$")]
	[string]$Volume,

	[Parameter(Mandatory = $false)]
	[string[]]$Root,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1000, 20000000)]
	[int]$Entries = 1000000,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Runs = 3,

	[Parameter(Mandatory = $false)]
	[ValidateRange(10, 60000)]
	[int]$CancelAfterMs = 500,

	[Parameter(Mandatory = $false)]
	[switch]$SkipBuild
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	$runner = [DiskScanRunner]::new($repoRoot)

	if ($Source -eq "Mft") {
		if (-not $Volume) {
			[ScriptControl]::StopOnFailure("-Source Mft needs -Volume <letter>")
		}
		if (-not [Elevation]::IsElevated()) {
			[ScriptControl]::StopOnFailure("-Source Mft reads the volume directly and needs an elevated console; start PowerShell as administrator")
		}
	}
	if (-not $SkipBuild) {
		[Logger]::Logger.Log("Building diskscan_bench (release)...", "Cyan")
		if (-not $runner.Build()) {
			[ScriptControl]::StopOnFailure("cargo build failed")
		}
	}
	$busy = [DiskScanRunner]::BusyBuildProcesses()
	if ($busy) {
		[ScriptControl]::StopOnFailure("cargo or rustc is running ($busy); a concurrent build invalidates the measurement")
	}

	$machine = [MachineState]::Capture()
	$runResults = @()
	$cancelResult = $null
	if ($Source -eq "Walker") {
		$roots = $Root
		if (-not $roots) {
			$tree = Join-Path $repoRoot "target\perf\diskscan-tree"
			[Logger]::Logger.Log("Generating (or reusing) $Entries entries under $tree...", "Cyan")
			if ($null -eq $runner.Invoke(@("--generate", $tree, "--entries", "$Entries"))) {
				[ScriptControl]::StopOnFailure("generating the synthetic tree failed")
			}
			$roots = @($tree)
		}
		$rootArgs = @($roots | ForEach-Object { "--root"; $_ })
		[Logger]::Logger.Log("Warm-up scan...", "Cyan")
		$null = $runner.Invoke($rootArgs)
		for ($i = 1; $i -le $Runs; $i++) {
			[Logger]::Logger.Log("Run $i of $Runs...", "Cyan")
			$result = $runner.Invoke($rootArgs)
			if ($null -eq $result) {
				[ScriptControl]::StopOnFailure("run $i failed")
			}
			$runResults += $result
		}
		[Logger]::Logger.Log("Cancel run after $CancelAfterMs ms...", "Cyan")
		$cancelResult = $runner.Invoke($rootArgs + @("--cancel-after-ms", "$CancelAfterMs"))
	}
	else {
		$letter = $Volume.TrimEnd(":")
		for ($i = 1; $i -le $Runs; $i++) {
			[Logger]::Logger.Log("MFT run $i of $Runs...", "Cyan")
			$arguments = @("--source", "mft", "--volume", $letter)
			if ($i -eq 1) {
				$arguments += "--parity"
			}
			$result = $runner.Invoke($arguments)
			if ($null -eq $result) {
				[ScriptControl]::StopOnFailure("MFT run $i failed")
			}
			$runResults += $result
		}
	}

	$report = [DiskScanReport]::Build($Source, $runResults, $cancelResult, $machine)
	$failures = [DiskScanBudget]::Evaluate($report)
	$report.failures = $failures
	$path = $runner.WriteResult($report)
	[Logger]::Logger.LogDisplay("Results: $path", "DarkGray")
	foreach ($line in [DiskScanBudget]::Lines($report)) {
		[Logger]::Logger.Log($line, "Cyan")
	}
	if ($failures.Count -gt 0) {
		[ScriptControl]::StopOnFailure("budget missed: " + ($failures -join "; "))
	}
	[Logger]::Logger.LogDisplay("PASS: every disk scan budget met", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}

#endregion Script Execution

#region Classes

class Elevation {
	static [bool] IsElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		$principal = [Security.Principal.WindowsPrincipal]::new($identity)
		return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}
}

class DiskScanStats {
	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) {
			return [double]::NaN
		}
		$sorted = $values | Sort-Object
		$middle = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) {
			return [double]$sorted[$middle]
		}
		return ([double]$sorted[$middle - 1] + [double]$sorted[$middle]) / 2
	}

	static [double] Spread([double[]]$values) {
		if ($values.Count -eq 0) {
			return [double]::NaN
		}
		$measure = $values | Measure-Object -Minimum -Maximum
		return [double]$measure.Maximum - [double]$measure.Minimum
	}

	static [hashtable] Summarize([object[]]$runs, [string]$field) {
		$values = [double[]]@($runs | Where-Object { $null -ne $_.$field } | ForEach-Object { [double]$_.$field })
		return @{
			median = [DiskScanStats]::Median($values)
			spread = [DiskScanStats]::Spread($values)
			values = $values
		}
	}
}

class DiskScanReport {
	static [string[]]$Fields = @("elapsed_ms", "entries_per_sec", "retained_bytes", "peak_rss_bytes", "records_per_sec", "reader_peak_bytes", "read_elapsed_ms")

	static [hashtable] Build([string]$source, [object[]]$runs, [object]$cancel, [hashtable]$machine) {
		$summary = @{}
		foreach ($field in [DiskScanReport]::Fields) {
			$summary[$field] = [DiskScanStats]::Summarize($runs, $field)
		}
		$first = $runs | Select-Object -First 1
		$parity = $null
		$withParity = $runs | Where-Object { $null -ne $_.parity_differences } | Select-Object -First 1
		if ($withParity) {
			$parity = [int]$withParity.parity_differences
		}
		$cancelLatency = $null
		if ($cancel -and $null -ne $cancel.cancel_latency_ms) {
			$cancelLatency = [double]$cancel.cancel_latency_ms
		}
		return @{
			source           = $source.ToLowerInvariant()
			entries          = [int64]$first.entries
			fsType           = $first.fs_type
			os               = $first.os
			runs             = $runs
			cancelRun        = $cancel
			cancelLatencyMs  = $cancelLatency
			parityDifferences = $parity
			summary          = $summary
			machine          = $machine
			capturedAtIso    = (Get-Date).ToUniversalTime().ToString("o")
			failures         = @()
		}
	}
}

class DiskScanBudget {
	static [double]$MinEntriesPerSec = 100000
	static [double]$MaxRetainedBytesPerMillion = 80MB
	static [double]$MaxPeakBytesPerMillion = 150MB
	static [double]$MaxCancelLatencyMs = 250
	static [double]$MaxMftMsPerMillion = 3000
	static [double]$MaxMftReaderPeakBytes = 64MB

	static [double] PerMillion([double]$value, [int64]$entries) {
		if ($entries -le 0) {
			return [double]::NaN
		}
		return $value * 1000000 / [math]::Max($entries, 1000000)
	}

	static [string[]] Evaluate([hashtable]$report) {
		$failures = [System.Collections.Generic.List[string]]::new()
		$entries = [int64]$report.entries
		$summary = $report.summary
		$retained = [DiskScanBudget]::PerMillion($summary["retained_bytes"].median, $entries)
		if ($retained -gt [DiskScanBudget]::MaxRetainedBytesPerMillion) {
			$failures.Add("retained memory $([math]::Round($retained / 1MB, 1)) MB per 1M entries over 80 MB")
		}
		$peak = [DiskScanBudget]::PerMillion($summary["peak_rss_bytes"].median, $entries)
		if ($peak -gt [DiskScanBudget]::MaxPeakBytesPerMillion) {
			$failures.Add("peak RSS $([math]::Round($peak / 1MB, 1)) MB per 1M entries over 150 MB")
		}
		if ($report.source -eq "walker") {
			$rate = $summary["entries_per_sec"].median
			if ($rate -lt [DiskScanBudget]::MinEntriesPerSec) {
				$failures.Add("throughput $([math]::Round($rate)) entries/s under 100000")
			}
			if ($null -eq $report.cancelLatencyMs) {
				$failures.Add("cancel latency not measured (the scan finished before the cancel)")
			}
			elseif ($report.cancelLatencyMs -gt [DiskScanBudget]::MaxCancelLatencyMs) {
				$failures.Add("cancel latency $($report.cancelLatencyMs) ms over 250 ms")
			}
		}
		else {
			$msPerMillion = [DiskScanBudget]::PerMillion($summary["elapsed_ms"].median, $entries)
			if ($msPerMillion -gt [DiskScanBudget]::MaxMftMsPerMillion) {
				$failures.Add("MFT scan $([math]::Round($msPerMillion)) ms per 1M entries over 3000 ms")
			}
			$reader = $summary["reader_peak_bytes"].median
			if ($reader -gt [DiskScanBudget]::MaxMftReaderPeakBytes) {
				$failures.Add("MFT reader peak $([math]::Round($reader / 1MB, 1)) MB over 64 MB")
			}
			if ($null -ne $report.parityDifferences -and $report.parityDifferences -gt 0) {
				$failures.Add("MFT vs walker parity: $($report.parityDifferences) unexplained folder differences")
			}
		}
		return $failures.ToArray()
	}

	static [string[]] Lines([hashtable]$report) {
		$summary = $report.summary
		$lines = @(
			"source $($report.source), $($report.entries) entries, fs $($report.fsType)",
			"elapsed median $([math]::Round($summary['elapsed_ms'].median)) ms (spread $([math]::Round($summary['elapsed_ms'].spread)) ms)",
			"throughput median $([math]::Round($summary['entries_per_sec'].median)) entries/s",
			"retained $([math]::Round($summary['retained_bytes'].median / 1MB, 1)) MB, peak RSS $([math]::Round($summary['peak_rss_bytes'].median / 1MB, 1)) MB"
		)
		if ($null -ne $report.cancelLatencyMs) {
			$lines += "cancel latency $($report.cancelLatencyMs) ms"
		}
		if ($null -ne $report.parityDifferences) {
			$lines += "parity differences $($report.parityDifferences)"
		}
		return $lines
	}
}

class DiskScanRunner {
	[string]$RepoRoot
	[string]$Exe

	DiskScanRunner([string]$repoRoot) {
		$this.RepoRoot = $repoRoot
		$this.Exe = Join-Path $repoRoot "target\release\examples\diskscan_bench.exe"
	}

	[bool] Build() {
		try {
			Push-Location $this.RepoRoot
			& cargo build --release -p uplink-osops --example diskscan_bench
			return $LASTEXITCODE -eq 0
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
		finally {
			Pop-Location
		}
	}

	static [string] BusyBuildProcesses() {
		$names = Get-Process -Name "cargo", "rustc" -ErrorAction SilentlyContinue | ForEach-Object { "$($_.ProcessName) $($_.Id)" }
		return ($names -join ", ")
	}

	[psobject] Invoke([string[]]$arguments) {
		try {
			$output = & $this.Exe @arguments
			if ($LASTEXITCODE -ne 0) {
				return $null
			}
			$json = ($output | Select-Object -Last 1)
			return $json | ConvertFrom-Json
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
	}

	[string] WriteResult([hashtable]$report) {
		$dir = Join-Path $this.RepoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $dir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$path = Join-Path $dir "diskscan-$stamp.json"
		$report | ConvertTo-Json -Depth 8 | Set-Content -Path $path -Encoding UTF8
		return $path
	}
}

#endregion Classes
