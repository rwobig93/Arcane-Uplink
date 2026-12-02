<#
.SYNOPSIS
	Pester spec for [WidgetBudgetReport] (scripts/perf/Measure-WidgetPerf.ps1):
	contamination handling, per-widget deltas against the N=0 baseline and the
	budget verdict. Pure logic exercised with synthetic window results - no
	live app.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

# One synthetic sampling-window result, the shape the real script attaches to
# each window before calling AddCount: the process totals plus an externalLoad
# verdict. `-Contaminated` sets the *provisional* decision (and, for tests that
# never call FinalizeExternalLoadExclusions, the only decision);
# `-ExternalLoadPercent` lets a test control the raw external-load reading
# FinalizeExternalLoadExclusions re-judges, independent of `-Contaminated` -
# defaults to matching `-Contaminated` (15.0 dirty / 0.5 clean).
function New-WindowResult {
	param(
		[double]$Cpu,
		[double]$Rss,
		[System.Nullable[double]]$PrivateMb,
		[bool]$Contaminated = $false,
		[System.Nullable[double]]$ExternalLoadPercent = $null
	)
	$percent = if ($null -ne $ExternalLoadPercent) { $ExternalLoadPercent } elseif ($Contaminated) { 15.0 } else { 0.5 }
	return [pscustomobject]@{
		cpuPercentOfOneCore = $Cpu
		peakRssMb           = $Rss
		privateMb           = $PrivateMb
		externalLoad        = [pscustomobject]@{
			isContaminated                      = $Contaminated
			provisionalIsContaminated           = $Contaminated
			externalCpuPercentOfOneCore         = $percent
			baselineExternalCpuPercentOfOneCore = $null
			deviationFromBaselinePercent        = $null
			offendingProcesses                  = @()
		}
	}
}

function New-Report {
	return [WidgetBudgetReport]::new("C:\repo", @{}, "full", "window", 10.0, 50.0)
}

Describe "WidgetBudgetReport.AddCount - contamination exclusion" {
	It "excludes a contaminated window from the median" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		# Two clean windows at 5% CPU, one dirty window at 90% (the
		# contamination spike) - median-of-3 would otherwise report ~90%.
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200))
		$results.Add((New-WindowResult -Cpu 5.5 -Rss 405 -PrivateMb 205))
		$results.Add((New-WindowResult -Cpu 90.0 -Rss 700 -PrivateMb 900 -Contaminated $true))
		$report.AddCount(2, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.cleanWindowCount | Should Be 2
		$entry.dirtyWindowCount | Should Be 1
		$entry.cpuMedian | Should Be 5.25
		$entry.privateMedian | Should Be 202.5
	}

	It "reports an N as NOT MEASURED (not 0, not a pass) when fewer than 2 clean windows remain" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200))
		$results.Add((New-WindowResult -Cpu 90.0 -Rss 700 -PrivateMb 900 -Contaminated $true))
		$results.Add((New-WindowResult -Cpu 92.0 -Rss 710 -PrivateMb 910 -Contaminated $true))
		$report.AddCount(4, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 4 }
		$entry.measured | Should Be $false
		$entry.cpuMedian | Should Be $null
		$entry.privateMedian | Should Be $null
		$entry.cleanWindowCount | Should Be 1
		$entry.dirtyWindowCount | Should Be 2
	}

	It "keeps private bytes unknown - never 0 - when no window carries a value" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb $null))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb $null))
		$report.AddCount(1, $results)

		$entry = $report.PerCount | Where-Object { $_.count -eq 1 }
		$entry.measured | Should Be $true
		$entry.privateMedian | Should Be $null
	}
}

Describe "WidgetBudgetReport.FinalizeExternalLoadExclusions - relative-to-baseline exclusion" {
	It "keeps every window clean on a uniformly busy run (steady desktop-hum baseline, ~1pt jitter)" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		# ~15-16% of one core of ordinary background load, ~1 point of
		# window-to-window jitter - must never be excluded.
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -ExternalLoadPercent 16.0))
		$results.Add((New-WindowResult -Cpu 5.2 -Rss 402 -PrivateMb 202 -ExternalLoadPercent 15.5))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.cleanWindowCount | Should Be 3
		$entry.dirtyWindowCount | Should Be 0
		($results | ForEach-Object { $_.externalLoad.isContaminated }) | Should Be @($false, $false, $false)
	}

	It "excludes a single outlier window that departs from the run's own baseline, even though it was under the absolute ceiling at capture time" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -ExternalLoadPercent 16.0))
		# Well under the 50% absolute ceiling (so the sampling loop would not
		# flag it provisionally), but far from this run's own baseline once
		# every window is known.
		$results.Add((New-WindowResult -Cpu 15.0 -Rss 700 -PrivateMb 900 -ExternalLoadPercent 48.0))
		$report.AddCount(2, $results)

		$beforeEntry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$beforeEntry.dirtyWindowCount | Should Be 0

		$report.FinalizeExternalLoadExclusions()

		$afterEntry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$afterEntry.measured | Should Be $true
		$afterEntry.cleanWindowCount | Should Be 2
		$afterEntry.dirtyWindowCount | Should Be 1
		$afterEntry.cpuMedian | Should Be 5.05

		$spikeWindow = $results | Where-Object { $_.externalLoad.externalCpuPercentOfOneCore -eq 48.0 }
		# provisionalIsContaminated is the honest record of the in-run
		# decision and must never be overwritten by the final judgment.
		$spikeWindow.externalLoad.provisionalIsContaminated | Should Be $false
		$spikeWindow.externalLoad.isContaminated | Should Be $true
		$spikeWindow.externalLoad.deviationFromBaselinePercent | Should Be 32.0
	}

	It "catches a uniformly pathological machine via the absolute ceiling even though every window agrees with this run's own baseline" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 20.0 -Rss 400 -PrivateMb 200 -ExternalLoadPercent 58.0))
		$results.Add((New-WindowResult -Cpu 21.0 -Rss 401 -PrivateMb 201 -ExternalLoadPercent 60.0))
		$results.Add((New-WindowResult -Cpu 22.0 -Rss 402 -PrivateMb 202 -ExternalLoadPercent 62.0))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $false
		$entry.cleanWindowCount | Should Be 0
		$entry.dirtyWindowCount | Should Be 3
		($results | ForEach-Object { $_.externalLoad.isContaminated }) | Should Be @($true, $true, $true)
	}

	It "does not catch a uniformly elevated but sub-ceiling run - the rule's documented false-negative behavior" {
		$report = New-Report
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 20.0 -Rss 400 -PrivateMb 200 -ExternalLoadPercent 39.0))
		$results.Add((New-WindowResult -Cpu 21.0 -Rss 401 -PrivateMb 201 -ExternalLoadPercent 40.0))
		$results.Add((New-WindowResult -Cpu 22.0 -Rss 402 -PrivateMb 202 -ExternalLoadPercent 41.0))
		$report.AddCount(2, $results)

		$report.FinalizeExternalLoadExclusions()

		$entry = $report.PerCount | Where-Object { $_.count -eq 2 }
		$entry.measured | Should Be $true
		$entry.dirtyWindowCount | Should Be 0
	}

	It "sets ExternalLoadFinalized only once FinalizeExternalLoadExclusions has run" {
		$report = New-Report
		$report.ExternalLoadFinalized | Should Be $false
		$results = New-Object System.Collections.Generic.List[psobject]
		$results.Add((New-WindowResult -Cpu 5.0 -Rss 400 -PrivateMb 200 -ExternalLoadPercent 15.0))
		$results.Add((New-WindowResult -Cpu 5.1 -Rss 401 -PrivateMb 201 -ExternalLoadPercent 16.0))
		$report.AddCount(0, $results)
		$report.FinalizeExternalLoadExclusions()
		$report.ExternalLoadFinalized | Should Be $true
	}
}

Describe "WidgetBudgetReport.DeltaEntries - per-widget cost against the N=0 baseline" {
	It "divides each count's delta from the baseline by that count" {
		$perCount = @(
			[pscustomobject]@{ count = 0; measured = $true; cpuMedian = 1.0; rssMedian = 100.0; privateMedian = 100.0 },
			[pscustomobject]@{ count = 1; measured = $true; cpuMedian = 1.5; rssMedian = 150.0; privateMedian = 160.0 },
			[pscustomobject]@{ count = 4; measured = $true; cpuMedian = 3.0; rssMedian = 300.0; privateMedian = 300.0 }
		)
		$entries = [WidgetBudgetReport]::DeltaEntries($perCount)
		$entries.Count | Should Be 2
		$n1 = $entries | Where-Object { $_.count -eq 1 }
		$n1.perWidgetCpu | Should Be 0.5
		$n1.perWidgetPrivateMb | Should Be 60.0
		$n4 = $entries | Where-Object { $_.count -eq 4 }
		$n4.perWidgetCpu | Should Be 0.5
		$n4.perWidgetPrivateMb | Should Be 50.0
		$n4.perWidgetRssMb | Should Be 50.0
	}

	It "computes the marginal between the two nearest measured counts when one N in between is unmeasured" {
		$perCount = @(
			[pscustomobject]@{ count = 0; measured = $true; cpuMedian = 1.0; rssMedian = 100.0; privateMedian = 40.0 },
			[pscustomobject]@{ count = 1; measured = $true; cpuMedian = 1.5; rssMedian = 150.0; privateMedian = 80.0 },
			[pscustomobject]@{ count = 2; measured = $false; cpuMedian = $null; rssMedian = $null; privateMedian = $null },
			[pscustomobject]@{ count = 4; measured = $true; cpuMedian = 2.5; rssMedian = 250.0; privateMedian = 200.0 }
		)
		$entries = [WidgetBudgetReport]::DeltaEntries($perCount)
		$entries.Count | Should Be 2
		($entries | Where-Object { $_.count -eq 2 }) | Should BeNullOrEmpty
		$n4 = $entries | Where-Object { $_.count -eq 4 }
		$n4.prevCount | Should Be 1
		$n4.addedWidgets | Should Be 3
		$n4.marginalPrivateMb | Should Be 40.0
	}

	It "returns nothing without a measured N=0 baseline" {
		$perCount = @(
			[pscustomobject]@{ count = 0; measured = $false; cpuMedian = $null; rssMedian = $null; privateMedian = $null },
			[pscustomobject]@{ count = 1; measured = $true; cpuMedian = 1.5; rssMedian = 150.0; privateMedian = 80.0 }
		)
		@([WidgetBudgetReport]::DeltaEntries($perCount)).Count | Should Be 0
	}

	It "leaves private-bytes figures unknown, never 0, when the baseline has no private data" {
		$perCount = @(
			[pscustomobject]@{ count = 0; measured = $true; cpuMedian = 1.0; rssMedian = 100.0; privateMedian = $null },
			[pscustomobject]@{ count = 1; measured = $true; cpuMedian = 1.5; rssMedian = 150.0; privateMedian = 80.0 }
		)
		$entries = [WidgetBudgetReport]::DeltaEntries($perCount)
		$entries[0].perWidgetPrivateMb | Should Be $null
		$entries[0].privatePass | Should Be $null
	}
}

Describe "WidgetBudgetReport.Verdict" {
	function New-Entry($cpuPass, $privatePass) {
		return [pscustomobject]@{ cpuPass = $cpuPass; privatePass = $privatePass }
	}

	It "passes only when every measured N passes both budgets" {
		[WidgetBudgetReport]::Verdict(@((New-Entry $true $true), (New-Entry $true $true))) | Should Be "PASS"
	}

	It "fails when any N exceeds either budget" {
		[WidgetBudgetReport]::Verdict(@((New-Entry $true $true), (New-Entry $false $true))) | Should Be "FAIL"
		[WidgetBudgetReport]::Verdict(@((New-Entry $true $false))) | Should Be "FAIL"
	}

	It "is UNKNOWN, never a pass, when private bytes are unknown and nothing failed" {
		[WidgetBudgetReport]::Verdict(@((New-Entry $true $null))) | Should Be "UNKNOWN"
	}

	It "is NOT MEASURED with no entries" {
		[WidgetBudgetReport]::Verdict(@()) | Should Be "NOT MEASURED"
	}

	It "checks the documented budgets" {
		[WidgetBudgetReport]::PrivateBudgetMb | Should Be 80.0
		[WidgetBudgetReport]::CpuBudgetPercent | Should Be 1.0
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
