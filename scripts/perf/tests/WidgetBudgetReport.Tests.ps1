<#
.SYNOPSIS
	Pester spec for [WidgetBudgetReport]'s contamination handling and pooled
	per-renderer aggregation (scripts/perf/Measure-WidgetPerf.ps1,
	2026-09-20 methodology fix for defects 1 and 2; contamination rule
	reworked in the 2026-09-19 follow-up from a fixed absolute threshold to
	one relative to the run's own baseline, plus an absolute safety net -
	see FinalizeExternalLoadExclusions's own describe block below). Pure
	logic exercised with synthetic window results - no live app.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

# One synthetic sampling-window result: cpuPercentOfOneCore/peakTotalRssMb
# (the totals AddCount already medianed before this fix), a `processes`
# breakdown (for TotalPrivateMb and for RendererCostAnalyzer's renderer rows)
# and an externalLoad verdict (defect 2) - the same shape the real script
# attaches to each $result before calling AddCount. `-Contaminated` sets the
# *provisional* decision (and, for tests that never call
# FinalizeExternalLoadExclusions, the only decision) the way the script's own
# sampling loop does; `-ExternalLoadPercent` lets a test control the raw
# external-load reading FinalizeExternalLoadExclusions re-judges, independent
# of `-Contaminated` - defaults to matching `-Contaminated` the way the
# original fixed-threshold tests below assumed (15.0 dirty / 0.5 clean).
function New-WindowResult {
	param(
		[double]$Cpu,
		[double]$Rss,
		[double]$PrivateMb,
		[int]$RendererCount,
		[int]$Count,
		[bool]$Contaminated = $false,
		[System.Nullable[double]]$ExternalLoadPercent = $null
	)
	$processes = @()
	$processes += [pscustomobject]@{ pid = 1; role = "host"; privateMb = ($PrivateMb - ($RendererCount * 40.0)); cpuPercentOfOneCore = 0 }
	for ($i = 0; $i -lt $RendererCount; $i++) {
		$processes += [pscustomobject]@{ pid = (10 + $i); role = "renderer"; privateMb = 40.0; cpuPercentOfOneCore = 0.3 }
	}
	$rendererRows = [RendererCostAnalyzer]::RendererRows($processes)
	$rendererCountOk = ($RendererCount -eq ($Count + 1))
	$rendererReadings = if ($rendererCountOk) { [RendererCostAnalyzer]::PerRendererReadings($rendererRows, $Count) } else { @() }
	$percent = if ($null -ne $ExternalLoadPercent) { $ExternalLoadPercent } elseif ($Contaminated) { 15.0 } else { 0.5 }
	return [pscustomobject]@{
		cpuPercentOfOneCore = $Cpu
		peakTotalRssMb      = $Rss
		processes           = $processes
		rendererCountOk     = $rendererCountOk
		rendererReadings    = $rendererReadings
		externalLoad        = [pscustomobject]@{
			isContaminated                     = $Contaminated
			provisionalIsContaminated          = $Contaminated
			externalCpuPercentOfOneCore        = $percent
			baselineExternalCpuPercentOfOneCore = $null
			deviationFromBaselinePercent       = $null
			offendingProcesses                 = @()
		}
	}
}

Describe "WidgetBudgetReport.AddCount - contamination exclusion" {
	It "excludes a contaminated window from the median" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		# Two clean windows at 5% CPU, one dirty window at 90% (the
		# contamination spike) - median-of-3 would otherwise report ~90%.
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 3 -Count 2))
		$results.Add((New-WindowResult -Cpu 5.5 -Rss 405 -PrivateMb 205 -RendererCount 3 -Count 2))
		$results.Add((New-WindowResult -Cpu 90.0 -Rss 700 -PrivateMb 900 -RendererCount 3 -Count 2 -Contaminated $true))
		$report.AddCount(2, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.cleanWindowCount | Should Be 2
		$entry.dirtyWindowCount | Should Be 1
		$entry.cpuMedian | Should Be 5.25
	}

	It "reports an N as NOT MEASURED (not 0, not a pass) when fewer than 2 clean windows remain" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 5 -Count 4))
		$results.Add((New-WindowResult -Cpu 90.0 -Rss 700 -PrivateMb 900 -RendererCount 5 -Count 4 -Contaminated $true))
		$results.Add((New-WindowResult -Cpu 92.0 -Rss 710 -PrivateMb 910 -RendererCount 5 -Count 4 -Contaminated $true))
		$report.AddCount(4, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 4 }
		$entry.measured | Should Be $false
		$entry.cpuMedian | Should Be $null
		$entry.privateMedian | Should Be $null
		$entry.rendererStats | Should Be $null
		$entry.cleanWindowCount | Should Be 1
		$entry.dirtyWindowCount | Should Be 2
	}
}

Describe "WidgetBudgetReport.AddCount - direct per-renderer stats" {
	It "summarizes only verified (count-matching) renderer readings" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		# N=1 needs 2 renderers (main + 1 widget); both clean windows match.
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 300 -PrivateMb 120 -RendererCount 2 -Count 1))
		$results.Add((New-WindowResult -Cpu 5.2 -Rss 302 -PrivateMb 122 -RendererCount 2 -Count 1))
		$report.AddCount(1, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 1 }
		$entry.rendererStats.private.count | Should Be 4
		$entry.rendererStats.private.median | Should Be 40.0
	}

	It "excludes a window whose renderer count does not match N+1 from renderer stats" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 300 -PrivateMb 120 -RendererCount 2 -Count 1))
		# Mismatched renderer count (3, not 2) - rendererCountOk is $false via
		# New-WindowResult's own check, so its readings must not be pooled.
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 301 -PrivateMb 200 -RendererCount 3 -Count 1))
		$report.AddCount(1, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 1 }
		$entry.rendererStats.private.count | Should Be 2
	}
}

Describe "WidgetBudgetReport.PooledRendererStats" {
	It "pools verified renderer readings across every measured N" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)

		$n0 = New-Object System.Collections.Generic.List[psobject]
		$n0.Add((New-WindowResult -Cpu 1.0 -Rss 150 -PrivateMb 40 -RendererCount 1 -Count 0))
		$n0.Add((New-WindowResult -Cpu 1.1 -Rss 151 -PrivateMb 40 -RendererCount 1 -Count 0))
		$report.AddCount(0, $n0)

		$n1 = New-Object System.Collections.Generic.List[psobject]
		$n1.Add((New-WindowResult -Cpu 1.4 -Rss 200 -PrivateMb 80 -RendererCount 2 -Count 1))
		$n1.Add((New-WindowResult -Cpu 1.5 -Rss 201 -PrivateMb 80 -RendererCount 2 -Count 1))
		$report.AddCount(1, $n1)

		$pooled = $report.PooledRendererStats()
		# N=0 contributes 1 renderer reading per window (x2 windows), N=1
		# contributes 2 per window (x2 windows) = 6 total.
		$pooled.private.count | Should Be 6
		$pooled.private.median | Should Be 40.0
	}

	It "excludes NOT MEASURED counts from the pool" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)

		$n0 = New-Object System.Collections.Generic.List[psobject]
		$n0.Add((New-WindowResult -Cpu 1.0 -Rss 150 -PrivateMb 40 -RendererCount 1 -Count 0))
		$n0.Add((New-WindowResult -Cpu 1.1 -Rss 151 -PrivateMb 40 -RendererCount 1 -Count 0))
		$report.AddCount(0, $n0)

		$n4 = New-Object System.Collections.Generic.List[psobject]
		$n4.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 5 -Count 4))
		$n4.Add((New-WindowResult -Cpu 90.0 -Rss 700 -PrivateMb 900 -RendererCount 5 -Count 4 -Contaminated $true))
		$n4.Add((New-WindowResult -Cpu 92.0 -Rss 710 -PrivateMb 910 -RendererCount 5 -Count 4 -Contaminated $true))
		$report.AddCount(4, $n4)

		$pooled = $report.PooledRendererStats()
		# Only N=0's 2 windows x 1 renderer each should be pooled.
		$pooled.private.count | Should Be 2
	}
}

Describe "WidgetBudgetReport.FinalizeExternalLoadExclusions - relative-to-baseline exclusion" {
	It "keeps every window clean on a uniformly busy run (steady desktop-hum baseline, ~1pt jitter)" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		# The live-probe steady baseline documented in the script's own doc
		# comment: ~15-16% of one core of ordinary background load, ~1 point
		# of window-to-window jitter - must never be excluded.
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 3 -Count 2 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -RendererCount 3 -Count 2 -ExternalLoadPercent 16.0))
		$results.Add((New-WindowResult -Cpu 5.2 -Rss 402 -PrivateMb 202 -RendererCount 3 -Count 2 -ExternalLoadPercent 15.5))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.cleanWindowCount | Should Be 3
		$entry.dirtyWindowCount | Should Be 0
		($results | ForEach-Object { $_.externalLoad.isContaminated }) | Should Be @($false, $false, $false)
	}

	It "excludes a single outlier window that departs from the run's own baseline, even though it was under the absolute ceiling at capture time" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 3 -Count 2 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -RendererCount 3 -Count 2 -ExternalLoadPercent 16.0))
		# GPU-activity-style excursion: well under the 50% absolute ceiling
		# (so the script's own sampling loop would not flag it provisionally
		# as it was captured), but far from this run's own baseline once
		# every window is known.
		$results.Add((New-WindowResult -Cpu 15.0 -Rss 700 -PrivateMb 900 -RendererCount 3 -Count 2 -ExternalLoadPercent 48.0))
		$report.AddCount(2, $results)

		# Before finalize: every window was provisionally clean (all under
		# the absolute ceiling, and there was no baseline yet to compare
		# against) - AddCount saw no outlier at incremental-flush time.
		$beforeEntry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$beforeEntry.dirtyWindowCount | Should Be 0

		$report.FinalizeExternalLoadExclusions()

		$afterEntry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$afterEntry.measured | Should Be $true
		$afterEntry.cleanWindowCount | Should Be 2
		$afterEntry.dirtyWindowCount | Should Be 1
		# cpuMedian is rebuilt from scratch and now excludes the outlier.
		$afterEntry.cpuMedian | Should Be 5.05

		$spikeWindow = $results | Where-Object { $_.externalLoad.externalCpuPercentOfOneCore -eq 48.0 }
		# provisionalIsContaminated is the honest record of the in-run
		# decision and must never be overwritten by the final judgment.
		$spikeWindow.externalLoad.provisionalIsContaminated | Should Be $false
		$spikeWindow.externalLoad.isContaminated | Should Be $true
		$spikeWindow.externalLoad.deviationFromBaselinePercent | Should Be 32.0
	}

	It "catches a uniformly pathological machine via the absolute ceiling even though every window agrees with this run's own baseline" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		# All three windows agree with each other (a purely relative rule
		# sees no outlier here) but the machine is pinned well above the
		# absolute ceiling throughout - the safety net this codebase's
		# -ExternalLoadAbsoluteCeilingPercent exists to catch.
		$results.Add((New-WindowResult -Cpu 20.0 -Rss 400 -PrivateMb 200 -RendererCount 3 -Count 2 -ExternalLoadPercent 58.0))
		$results.Add((New-WindowResult -Cpu 21.0 -Rss 401 -PrivateMb 201 -RendererCount 3 -Count 2 -ExternalLoadPercent 60.0))
		$results.Add((New-WindowResult -Cpu 22.0 -Rss 402 -PrivateMb 202 -RendererCount 3 -Count 2 -ExternalLoadPercent 62.0))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		# Fewer than 2 clean windows remain - NOT MEASURED, never a pass.
		$entry.measured | Should Be $false
		$entry.cleanWindowCount | Should Be 0
		$entry.dirtyWindowCount | Should Be 3
		($results | ForEach-Object { $_.externalLoad.isContaminated }) | Should Be @($true, $true, $true)
	}

	It "does not catch a uniformly elevated but sub-ceiling run - the rule's documented false-negative behavior" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$results = New-Object System.Collections.Generic.List[psobject]
		# Uniformly at ~40% of one core the whole time: below the 50%
		# absolute ceiling, and every window agrees with the others, so
		# neither check fires - this run reports as clean even though it was
		# degraded throughout. This is the rule's honest, accepted limitation
		# (see -ExternalLoadDeviationThresholdPercent's own doc comment).
		$results.Add((New-WindowResult -Cpu 20.0 -Rss 400 -PrivateMb 200 -RendererCount 3 -Count 2 -ExternalLoadPercent 39.0))
		$results.Add((New-WindowResult -Cpu 21.0 -Rss 401 -PrivateMb 201 -RendererCount 3 -Count 2 -ExternalLoadPercent 40.0))
		$results.Add((New-WindowResult -Cpu 22.0 -Rss 402 -PrivateMb 202 -RendererCount 3 -Count 2 -ExternalLoadPercent 41.0))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.dirtyWindowCount | Should Be 0
	}

	It "sets ExternalLoadFinalized only once FinalizeExternalLoadExclusions has run" {
		$report = [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
		$report.ExternalLoadFinalized | Should Be $false
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -RendererCount 1 -Count 0 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -RendererCount 1 -Count 0 -ExternalLoadPercent 16.0))
		$report.AddCount(0, $results)
		$report.FinalizeExternalLoadExclusions()
		$report.ExternalLoadFinalized | Should Be $true
	}
}

Describe "WidgetBudgetReport.MarginalEntries - skips NOT MEASURED counts" {
	It "computes the marginal between the two nearest measured counts when one N in between is unmeasured" {
		$perCount = @(
			[pscustomobject]@{ count = 0; measured = $true; cpuMedian = 1.0; rssMedian = 100.0; privateMedian = 40.0 },
			[pscustomobject]@{ count = 1; measured = $true; cpuMedian = 1.5; rssMedian = 150.0; privateMedian = 80.0 },
			[pscustomobject]@{ count = 2; measured = $false; cpuMedian = $null; rssMedian = $null; privateMedian = $null },
			[pscustomobject]@{ count = 4; measured = $true; cpuMedian = 2.5; rssMedian = 250.0; privateMedian = 200.0 }
		)
		$entries = [WidgetBudgetReport]::MarginalEntries($perCount)
		$entries.Count | Should Be 2
		($entries | Where-Object { $_.count -eq 2 }) | Should BeNullOrEmpty
		$n4Entry = $entries | Where-Object { $_.count -eq 4 }
		$n4Entry.prevCount | Should Be 1
		$n4Entry.addedWidgets | Should Be 3
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
