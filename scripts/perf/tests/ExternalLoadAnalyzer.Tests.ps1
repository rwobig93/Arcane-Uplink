<#
.SYNOPSIS
	Pester spec for [ExternalLoadAnalyzer] (scripts/perf/Measure-WidgetPerf.ps1)
	- the contaminated-window detector added to fix defect 2 (2026-09-20
	methodology analysis: a run's `full` N=4 windows were contaminated by
	`brave`/`claude` CPU use and the median-of-3 silently picked one), reworked
	(2026-09-19 follow-up) from a fixed absolute threshold to a rule relative
	to this run's own baseline external load, plus an absolute safety net for
	a uniformly pathological machine - see [ExternalLoadAnalyzer]'s own doc
	comment in the script for the exact rule and constants. Pure logic,
	synthetic cumulative-CPU-seconds snapshots and plain percentages - no live
	process tree.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "ExternalLoadAnalyzer.Diff" {
	It "computes the CPU-seconds burned by each non-excluded process during the window" {
		$start = @{ 100 = @{ name = "brave"; cpuSeconds = 50.0 }; 200 = @{ name = "svchost"; cpuSeconds = 10.0 } }
		$end = @{ 100 = @{ name = "brave"; cpuSeconds = 56.0 }; 200 = @{ name = "svchost"; cpuSeconds = 10.2 } }
		$rows = [ExternalLoadAnalyzer]::Diff($start, $end, @())
		($rows | Where-Object { $_.name -eq "brave" }).cpuSeconds | Should Be 6.0
		($rows | Where-Object { $_.name -eq "svchost" }).cpuSeconds | Should Be 0.2
	}

	It "excludes pids in excludePids - the app's own tree and this script's own PowerShell" {
		$start = @{ 100 = @{ name = "brave"; cpuSeconds = 50.0 }; 300 = @{ name = "uplink-ui"; cpuSeconds = 5.0 } }
		$end = @{ 100 = @{ name = "brave"; cpuSeconds = 56.0 }; 300 = @{ name = "uplink-ui"; cpuSeconds = 5.4 } }
		$rows = [ExternalLoadAnalyzer]::Diff($start, $end, @(300))
		$rows.Count | Should Be 1
		$rows[0].name | Should Be "brave"
	}

	It "charges a process born mid-window its full end-of-window CPU-seconds, not a negative delta" {
		$start = @{}
		$end = @{ 400 = @{ name = "newproc"; cpuSeconds = 2.5 } }
		$rows = [ExternalLoadAnalyzer]::Diff($start, $end, @())
		$rows.Count | Should Be 1
		$rows[0].cpuSeconds | Should Be 2.5
	}

	It "drops a process with zero or negative delta (e.g. counter noise) rather than reporting negative load" {
		$start = @{ 100 = @{ name = "steady"; cpuSeconds = 10.0 } }
		$end = @{ 100 = @{ name = "steady"; cpuSeconds = 10.0 } }
		$rows = [ExternalLoadAnalyzer]::Diff($start, $end, @())
		$rows.Count | Should Be 0
	}

	It "sorts rows by CPU-seconds descending" {
		$start = @{ 1 = @{ name = "a"; cpuSeconds = 0 }; 2 = @{ name = "b"; cpuSeconds = 0 } }
		$end = @{ 1 = @{ name = "a"; cpuSeconds = 1.0 }; 2 = @{ name = "b"; cpuSeconds = 5.0 } }
		$rows = [ExternalLoadAnalyzer]::Diff($start, $end, @())
		$rows[0].name | Should Be "b"
		$rows[1].name | Should Be "a"
	}
}

Describe "ExternalLoadAnalyzer.Evaluate" {
	It "computes external load as percent of one logical core - raw measurement only, no contamination decision" {
		$rows = @([pscustomobject]@{ pid = 1; name = "idle-noise"; cpuSeconds = 0.3 })
		$result = [ExternalLoadAnalyzer]::Evaluate($rows, 30.0)
		# 0.3s / 30s = 1% of one core
		$result.externalCpuPercentOfOneCore | Should Be 1.0
		($result.PSObject.Properties.Name -contains "isContaminated") | Should Be $false
	}

	It "reproduces the observed brave+claude episode's raw percentage" {
		$rows = @(
			[pscustomobject]@{ pid = 1; name = "claude"; cpuSeconds = 6.3 },
			[pscustomobject]@{ pid = 2; name = "brave"; cpuSeconds = 3.3 }
		)
		# 9.6s / 30s = 32% of one core - matches the ~19-23% (claude) + 10-12%
		# (brave) episode from the 2026-09-20 analysis.
		$result = [ExternalLoadAnalyzer]::Evaluate($rows, 30.0)
		$result.externalCpuPercentOfOneCore | Should Be 32.0
		($result.offendingProcesses | Select-Object -First 1).name | Should Be "claude"
	}

	It "returns unknown-safe zero for an empty diff" {
		$result = [ExternalLoadAnalyzer]::Evaluate(@(), 30.0)
		$result.externalCpuPercentOfOneCore | Should Be 0.0
		$result.offendingProcesses.Count | Should Be 0
	}

	It "reports at most the top 5 offending processes" {
		$rows = 1..8 | ForEach-Object { [pscustomobject]@{ pid = $_; name = "proc$_"; cpuSeconds = 10.0 - $_ } }
		$result = [ExternalLoadAnalyzer]::Evaluate($rows, 30.0)
		$result.offendingProcesses.Count | Should Be 5
	}
}

Describe "ExternalLoadAnalyzer.Baseline" {
	It "is the median external load across every window in the run" {
		[ExternalLoadAnalyzer]::Baseline(@(15.0, 16.0, 15.5)) | Should Be 15.5
	}

	It "averages the two middle values for an even-sized set" {
		[ExternalLoadAnalyzer]::Baseline(@(10.0, 20.0, 30.0, 40.0)) | Should Be 25.0
	}

	It "returns 0.0 for no data, so Judge falls back entirely on the absolute ceiling" {
		[ExternalLoadAnalyzer]::Baseline(@()) | Should Be 0.0
	}

	It "matches the live-probe steady desktop baseline (~15-16% of one core) reported in the script's own doc comment" {
		# Two real windows from a live probe on a normal, busy developer
		# desktop: 16.52% and 15.56% of one core, ~30s apart.
		[ExternalLoadAnalyzer]::Baseline(@(16.52, 15.56)) | Should Be 16.04
	}
}

Describe "ExternalLoadAnalyzer.Judge" {
	It "is clean when a window matches this run's own steady baseline (the live-probe desktop-hum case)" {
		# Baseline ~16.04% (see Baseline's own test); both windows sit within
		# ~1 point of it - exactly the case that must never be excluded.
		$result = [ExternalLoadAnalyzer]::Judge(16.52, 16.04, 10.0, 50.0)
		$result.isContaminated | Should Be $false
		$result.deviationFromBaselinePercent | Should Be 0.48
	}

	It "is contaminated when a window departs from the baseline by more than the deviation threshold - the +35pt GPU-activity excursion" {
		# Baseline 16%, this window at 51% (+35 points) - the magnitude of
		# excursion documented in the script's own module doc.
		$result = [ExternalLoadAnalyzer]::Judge(51.0, 16.0, 10.0, 50.0)
		$result.isContaminated | Should Be $true
		$result.deviationFromBaselinePercent | Should Be 35.0
	}

	It "is clean right at the deviation threshold boundary (strictly greater-than, not greater-or-equal)" {
		[ExternalLoadAnalyzer]::Judge(26.0, 16.0, 10.0, 50.0).isContaminated | Should Be $false
	}

	It "is contaminated once a hair past the deviation threshold" {
		[ExternalLoadAnalyzer]::Judge(26.01, 16.0, 10.0, 50.0).isContaminated | Should Be $true
	}

	It "is contaminated via the absolute ceiling even with zero deviation from baseline - the pathological pinned-machine case" {
		# Every window uniformly at 80% of one core: no deviation from a
		# baseline that is itself 80%, but still pathological - the ceiling
		# alone must catch this since the relative rule cannot.
		$result = [ExternalLoadAnalyzer]::Judge(80.0, 80.0, 10.0, 50.0)
		$result.isContaminated | Should Be $true
		$result.deviationFromBaselinePercent | Should Be 0.0
	}

	It "is clean when both the deviation and the absolute ceiling checks pass" {
		[ExternalLoadAnalyzer]::Judge(18.0, 16.0, 10.0, 50.0).isContaminated | Should Be $false
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
