using module ".\PerfCommon.psm1"

<#
.SYNOPSIS
	Runs the store writer benchmark (crates/uplink-store/tests/bench_writer.rs)
	at two or more git refs on the same machine, so a CPU or bytes-written
	difference between them can be told apart from machine noise.

.DESCRIPTION
	For each ref, creates a detached git worktree under temp/perf/bisect-<ref>,
	builds the benchmark in release, then runs it -Repeats times with
	`--ignored --nocapture --test-threads=1` under a per-run timeout. Machine
	wide CPU load is sampled before each run (idle baseline) and every two
	seconds while it runs. The benchmark's own output lines are parsed for the
	wall-clock proxy percentage, the process CPU time and percentage, and the
	bytes written to storage, for both cadences (per tick and 5 s window).

	Writes temp/perf/store-writer-bisect-<timestamp>.json and a matching .md
	table, then removes the worktrees (and the shared build directory unless
	-KeepTarget is given). A cargo or rustc process running before a run
	invalidates it, so the script refuses to start while one is running.

	Run it on a quiet machine, ideally the physical one the budget was
	recorded on. It is long-running by design: each run writes 7.2M samples
	twice.

.PARAMETER Refs
	Git refs to compare. Default main and 17472ce^.

.PARAMETER Repeats
	Runs per ref. Default 3.

.PARAMETER TimeoutMinutes
	Timeout for each benchmark run. Default 45.

.PARAMETER KeepTarget
	Keep the shared build directory temp/perf/bisect-target for a rerun.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-StoreWriterBisect.ps1

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-StoreWriterBisect.ps1 -Refs main,17472ce^ -Repeats 5 -KeepTarget

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-StoreWriterBisect.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string[]]$Refs = @("main", "17472ce^"),

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 3,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 600)]
	[int]$TimeoutMinutes = 45,

	[Parameter(Mandatory = $false)]
	[switch]$KeepTarget
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	$outDir = Join-Path $repoRoot "temp\perf"
	$runner = [BisectRunner]::new($repoRoot, $outDir, $TimeoutMinutes)

	$busy = [BisectRunner]::BusyBuildProcesses()
	if ($busy) {
		[ScriptControl]::StopOnFailure("cargo or rustc is running ($busy); a concurrent build invalidates the measurement")
	}

	$machine = [MachineState]::Capture()
	$results = @()
	try {
		foreach ($ref in $Refs) {
			$worktree = $runner.AddWorktree($ref)
			if (-not $worktree) {
				[ScriptControl]::StopOnFailure("could not create a worktree for $ref")
			}
			[Logger]::Logger.Log("Building the benchmark at $ref (release)...", "Cyan")
			if (-not $runner.Build($worktree)) {
				[ScriptControl]::StopOnFailure("build failed at $ref")
			}
			for ($i = 1; $i -le $Repeats; $i++) {
				[Logger]::Logger.Log("$ref run $i of $Repeats (timeout $TimeoutMinutes min)...", "Cyan")
				$run = $runner.Run($worktree, $ref, $i)
				if ($null -eq $run) {
					[ScriptControl]::StopOnFailure("run $i at $ref failed or timed out")
				}
				$results += $run
			}
		}
	}
	finally {
		$runner.Cleanup($KeepTarget.IsPresent)
	}

	$report = [BisectReport]::Build($Refs, $results, $machine)
	$paths = $runner.WriteReport($report)
	[Logger]::Logger.LogDisplay("Results: $($paths.json)", "DarkGray")
	[Logger]::Logger.Log("Table: $($paths.markdown)", "DarkGray")
	foreach ($line in ([BisectReport]::Markdown($report) -split "`n")) {
		[Logger]::Logger.Log($line, "Cyan")
	}
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}

#endregion Script Execution

#region Classes

class BenchOutputParser {
	static [string]$WallPattern = "bench_writer \[(?<label>[^\]]+)\]: (?<writes>\d+) writes .*? in (?<elapsed>[0-9.]+)(?<unit>[a-z]{1,2}|\S{2}) wall-clock \((?<rows>\d+) rows/s\) => (?<proxy>[0-9.]+)%"
	static [string]$ProcessPattern = "bench_writer \[(?<label>[^\]]+)\]: process (?<cpu>[0-9.]+)s cpu \((?<user>[0-9.]+)s user \+ (?<kernel>[0-9.]+)s kernel\) => (?<real>[0-9.]+)%.*?wrote (?<written>[0-9.]+) MiB to storage; db (?<db>[0-9.]+) MiB \+ wal (?<wal>[0-9.]+) MiB"

	static [double] ToSeconds([string]$value, [string]$unit) {
		$number = [double]::Parse($value, [cultureinfo]::InvariantCulture)
		switch ($unit) {
			"m" { return $number * 60 }
			"s" { return $number }
			"ms" { return $number / 1000 }
			"ns" { return $number / 1000000000 }
			default { return $number / 1000000 }
		}
		return $number
	}

	static [double] Num([string]$value) {
		return [double]::Parse($value, [cultureinfo]::InvariantCulture)
	}

	# One record per cadence label found in the output; a label whose two
	# lines are not both present is omitted.
	static [object[]] Parse([string]$text) {
		$wall = @{}
		$process = @{}
		foreach ($line in ($text -split "\r?\n")) {
			$m = [regex]::Match($line, [BenchOutputParser]::WallPattern)
			if ($m.Success) {
				$wall[$m.Groups["label"].Value] = $m
				continue
			}
			$m = [regex]::Match($line, [BenchOutputParser]::ProcessPattern)
			if ($m.Success) {
				$process[$m.Groups["label"].Value] = $m
			}
		}
		$records = @()
		foreach ($label in $wall.Keys) {
			if (-not $process.ContainsKey($label)) {
				continue
			}
			$w = $wall[$label]
			$p = $process[$label]
			$records += [pscustomobject]@{
				label          = $label
				writes         = [int64]$w.Groups["writes"].Value
				wallSeconds    = [BenchOutputParser]::ToSeconds($w.Groups["elapsed"].Value, $w.Groups["unit"].Value)
				rowsPerSec     = [double]$w.Groups["rows"].Value
				proxyPercent   = [BenchOutputParser]::Num($w.Groups["proxy"].Value)
				cpuSeconds     = [BenchOutputParser]::Num($p.Groups["cpu"].Value)
				userSeconds    = [BenchOutputParser]::Num($p.Groups["user"].Value)
				kernelSeconds  = [BenchOutputParser]::Num($p.Groups["kernel"].Value)
				cpuPercent     = [BenchOutputParser]::Num($p.Groups["real"].Value)
				writtenMiB     = [BenchOutputParser]::Num($p.Groups["written"].Value)
				dbMiB          = [BenchOutputParser]::Num($p.Groups["db"].Value)
				walMiB         = [BenchOutputParser]::Num($p.Groups["wal"].Value)
			}
		}
		return @($records | Sort-Object label)
	}
}

class BisectStats {
	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) {
			return [double]::NaN
		}
		$sorted = @($values | Sort-Object)
		$middle = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) {
			return [double]$sorted[$middle]
		}
		return ([double]$sorted[$middle - 1] + [double]$sorted[$middle]) / 2
	}
}

class BisectReport {
	static [string[]]$Fields = @("proxyPercent", "cpuPercent", "userSeconds", "kernelSeconds", "writtenMiB", "dbMiB")

	# runs: objects with ref, repeat, loadBefore, loadDuring and cadences (Parse records).
	static [hashtable] Build([string[]]$refs, [object[]]$runs, [hashtable]$machine) {
		$summary = [ordered]@{}
		foreach ($ref in $refs) {
			$refRuns = @($runs | Where-Object { $_.ref -eq $ref })
			$labels = @($refRuns | ForEach-Object { $_.cadences } | ForEach-Object { $_.label } | Sort-Object -Unique)
			$perLabel = [ordered]@{}
			foreach ($label in $labels) {
				$records = @($refRuns | ForEach-Object { $_.cadences } | Where-Object { $_.label -eq $label })
				$row = [ordered]@{ runs = $records.Count }
				foreach ($field in [BisectReport]::Fields) {
					$row[$field] = [BisectStats]::Median([double[]]@($records | ForEach-Object { [double]$_.$field }))
				}
				$row["loadBefore"] = [BisectStats]::Median([double[]]@($refRuns | Where-Object { $null -ne $_.loadBefore } | ForEach-Object { [double]$_.loadBefore }))
				$row["loadDuring"] = [BisectStats]::Median([double[]]@($refRuns | Where-Object { $null -ne $_.loadDuring } | ForEach-Object { [double]$_.loadDuring }))
				$perLabel[$label] = $row
			}
			$summary[$ref] = $perLabel
		}
		return @{
			refs          = $refs
			runs          = $runs
			summary       = $summary
			machine       = $machine
			capturedAtIso = (Get-Date).ToUniversalTime().ToString("o")
		}
	}

	static [string] Markdown([hashtable]$report) {
		$lines = [System.Collections.Generic.List[string]]::new()
		$lines.Add("| Ref | Cadence | Runs | Wall proxy % | Process CPU % | User s | Kernel s | Written MiB | Load before % | Load during % |")
		$lines.Add("|---|---|---|---|---|---|---|---|---|---|")
		foreach ($ref in $report.refs) {
			$perLabel = $report.summary[$ref]
			foreach ($label in $perLabel.Keys) {
				$r = $perLabel[$label]
				$cells = @(
					$ref, $label, $r.runs,
					[math]::Round($r.proxyPercent, 3), [math]::Round($r.cpuPercent, 3),
					[math]::Round($r.userSeconds, 1), [math]::Round($r.kernelSeconds, 1),
					[math]::Round($r.writtenMiB, 0),
					[math]::Round($r.loadBefore, 1), [math]::Round($r.loadDuring, 1)
				)
				$lines.Add("| " + ($cells -join " | ") + " |")
			}
		}
		return ($lines -join "`n")
	}
}

class BisectRunner {
	[string]$RepoRoot
	[string]$OutDir
	[string]$TargetDir
	[int]$TimeoutMinutes
	[System.Collections.Generic.List[string]]$Worktrees

	BisectRunner([string]$repoRoot, [string]$outDir, [int]$timeoutMinutes) {
		$this.RepoRoot = $repoRoot
		$this.OutDir = $outDir
		$this.TargetDir = Join-Path $outDir "bisect-target"
		$this.TimeoutMinutes = $timeoutMinutes
		$this.Worktrees = [System.Collections.Generic.List[string]]::new()
	}

	static [string] BusyBuildProcesses() {
		$names = Get-Process -Name "cargo", "rustc" -ErrorAction SilentlyContinue | ForEach-Object { "$($_.ProcessName) $($_.Id)" }
		return ($names -join ", ")
	}

	static [string] SafeName([string]$ref) {
		return ($ref -replace "[^A-Za-z0-9]+", "-").Trim("-")
	}

	[string] AddWorktree([string]$ref) {
		try {
			New-Item -ItemType Directory -Force -Path $this.OutDir | Out-Null
			$path = Join-Path $this.OutDir ("bisect-" + [BisectRunner]::SafeName($ref))
			if (Test-Path $path) {
				& git -C $this.RepoRoot worktree remove --force $path 2>&1 | Out-Null
			}
			& git -C $this.RepoRoot worktree add --detach $path $ref 2>&1 | Out-Null
			if ($LASTEXITCODE -ne 0) {
				return ""
			}
			$this.Worktrees.Add($path)
			return $path
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return ""
		}
	}

	[bool] Build([string]$worktree) {
		try {
			$env:CARGO_TARGET_DIR = $this.TargetDir
			Push-Location $worktree
			& cargo test --release -p uplink-store --test bench_writer --no-run
			return $LASTEXITCODE -eq 0
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
		finally {
			Pop-Location
			Remove-Item Env:\CARGO_TARGET_DIR -ErrorAction SilentlyContinue
		}
	}

	# Machine-wide CPU busy percentage, or $null when the counter is unavailable.
	static [object] SampleMachineCpu() {
		try {
			$total = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"
			return [double]$total.PercentProcessorTime
		}
		catch {
			return $null
		}
	}

	static [object] Average([double[]]$samples) {
		if ($samples.Count -eq 0) {
			return $null
		}
		return [math]::Round(($samples | Measure-Object -Average).Average, 1)
	}

	[psobject] Run([string]$worktree, [string]$ref, [int]$repeat) {
		$process = $null
		try {
			$before = @()
			for ($i = 0; $i -lt 5; $i++) {
				$sample = [BisectRunner]::SampleMachineCpu()
				if ($null -ne $sample) {
					$before += $sample
				}
				Start-Sleep -Seconds 1
			}

			$stamp = [BisectRunner]::SafeName($ref)
			$stdout = Join-Path $this.OutDir "bisect-$stamp-run$repeat.out.txt"
			$stderr = Join-Path $this.OutDir "bisect-$stamp-run$repeat.err.txt"
			$env:CARGO_TARGET_DIR = $this.TargetDir
			$process = Start-Process -FilePath "cargo" -WorkingDirectory $worktree -NoNewWindow -PassThru `
				-RedirectStandardOutput $stdout -RedirectStandardError $stderr `
				-ArgumentList @("test", "--release", "-p", "uplink-store", "--test", "bench_writer", "--", "--ignored", "--nocapture", "--test-threads=1")
			$null = $process.Handle
			Remove-Item Env:\CARGO_TARGET_DIR -ErrorAction SilentlyContinue

			$during = @()
			$deadline = (Get-Date).AddMinutes($this.TimeoutMinutes)
			while (-not $process.HasExited) {
				if ((Get-Date) -gt $deadline) {
					& taskkill /T /F /PID $process.Id 2>&1 | Out-Null
					[Logger]::Logger.LogDisplay("FAILURE: $ref run $repeat timed out after $($this.TimeoutMinutes) min", "Red")
					return $null
				}
				$sample = [BisectRunner]::SampleMachineCpu()
				if ($null -ne $sample) {
					$during += $sample
				}
				Start-Sleep -Seconds 2
			}
			$process.WaitForExit()
			$text = (Get-Content -Raw -Path $stdout -ErrorAction SilentlyContinue) + "`n" + (Get-Content -Raw -Path $stderr -ErrorAction SilentlyContinue)
			if ($process.ExitCode -ne 0) {
				[Logger]::Logger.LogDisplay("FAILURE: $ref run $repeat exited with $($process.ExitCode); see $stdout", "Red")
				return $null
			}
			$cadences = [BenchOutputParser]::Parse($text)
			if ($cadences.Count -eq 0) {
				[Logger]::Logger.LogDisplay("FAILURE: no bench_writer lines in the output of $ref run $repeat; see $stdout", "Red")
				return $null
			}
			return [pscustomobject]@{
				ref        = $ref
				repeat     = $repeat
				loadBefore = [BisectRunner]::Average([double[]]$before)
				loadDuring = [BisectRunner]::Average([double[]]$during)
				cadences   = $cadences
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
		finally {
			if ($process -and -not $process.HasExited) {
				& taskkill /T /F /PID $process.Id 2>&1 | Out-Null
			}
			Remove-Item Env:\CARGO_TARGET_DIR -ErrorAction SilentlyContinue
		}
	}

	[void] Cleanup([bool]$keepTarget) {
		foreach ($path in $this.Worktrees) {
			try {
				& git -C $this.RepoRoot worktree remove --force $path 2>&1 | Out-Null
			}
			catch {
				[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			}
		}
		$this.Worktrees.Clear()
		& git -C $this.RepoRoot worktree prune 2>&1 | Out-Null
		if (-not $keepTarget -and (Test-Path $this.TargetDir)) {
			Remove-Item -Recurse -Force $this.TargetDir -ErrorAction SilentlyContinue
		}
	}

	[hashtable] WriteReport([hashtable]$report) {
		New-Item -ItemType Directory -Force -Path $this.OutDir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$json = Join-Path $this.OutDir "store-writer-bisect-$stamp.json"
		$markdown = Join-Path $this.OutDir "store-writer-bisect-$stamp.md"
		$report | ConvertTo-Json -Depth 8 | Set-Content -Path $json -Encoding UTF8
		[BisectReport]::Markdown($report) | Set-Content -Path $markdown -Encoding UTF8
		return @{ json = $json; markdown = $markdown }
	}
}

#endregion Classes
