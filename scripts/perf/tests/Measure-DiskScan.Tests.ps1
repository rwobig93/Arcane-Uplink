<#
.SYNOPSIS
	Pester spec for the pure parts of scripts/perf/Measure-DiskScan.ps1:
	median and spread, the result shape and the budget evaluation for both
	sources. No real scan.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-DiskScan.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

function New-WalkerRun([double]$elapsed, [double]$rate, [double]$retained, [double]$peak) {
	return [pscustomobject]@{
		source          = "walker"
		entries         = 1000000
		elapsed_ms      = $elapsed
		entries_per_sec = $rate
		retained_bytes  = $retained
		peak_rss_bytes  = $peak
		fs_type         = "NTFS"
		os              = "windows"
	}
}

Describe "DiskScanStats" {
	It "takes the middle value of an odd count" {
		[DiskScanStats]::Median([double[]]@(30, 10, 20)) | Should Be 20
	}

	It "averages the two middle values of an even count" {
		[DiskScanStats]::Median([double[]]@(10, 20, 30, 40)) | Should Be 25
	}

	It "reports the spread as max minus min" {
		[DiskScanStats]::Spread([double[]]@(5, 9, 7)) | Should Be 4
	}

	It "skips runs without the field" {
		$runs = @([pscustomobject]@{ x = 1 }, [pscustomobject]@{ y = 2 })
		([DiskScanStats]::Summarize($runs, "x")).median | Should Be 1
	}
}

Describe "DiskScanReport.Build" {
	It "has the fields the result file promises" {
		$runs = @((New-WalkerRun 9000 111111 40MB 90MB), (New-WalkerRun 8000 125000 40MB 95MB))
		$cancel = [pscustomobject]@{ cancel_latency_ms = 42.5 }
		$report = [DiskScanReport]::Build("Walker", $runs, $cancel, @{ hostname = "test" })
		$report.source | Should Be "walker"
		$report.entries | Should Be 1000000
		$report.cancelLatencyMs | Should Be 42.5
		$report.summary["elapsed_ms"].median | Should Be 8500
		$report.summary["entries_per_sec"].spread | Should Be 13889
		$report.machine.hostname | Should Be "test"
		$report.ContainsKey("failures") | Should Be $true
		$report.ContainsKey("capturedAtIso") | Should Be $true
	}

	It "takes the parity count from the run that measured it" {
		$runs = @(
			[pscustomobject]@{ entries = 1000000; elapsed_ms = 2000; parity_differences = 3 },
			[pscustomobject]@{ entries = 1000000; elapsed_ms = 1900 }
		)
		$report = [DiskScanReport]::Build("Mft", $runs, $null, @{})
		$report.parityDifferences | Should Be 3
		$report.cancelLatencyMs | Should Be $null
	}
}

Describe "DiskScanBudget.Evaluate" {
	It "passes a walker run within every budget" {
		$runs = @((New-WalkerRun 8000 125000 40MB 90MB))
		$report = [DiskScanReport]::Build("Walker", $runs, [pscustomobject]@{ cancel_latency_ms = 80 }, @{})
		@([DiskScanBudget]::Evaluate($report)).Count | Should Be 0
	}

	It "names each walker metric that misses" {
		$runs = @((New-WalkerRun 20000 50000 90MB 200MB))
		$report = [DiskScanReport]::Build("Walker", $runs, [pscustomobject]@{ cancel_latency_ms = 400 }, @{})
		$failures = [DiskScanBudget]::Evaluate($report) -join "|"
		$failures | Should Match "throughput"
		$failures | Should Match "retained memory"
		$failures | Should Match "peak RSS"
		$failures | Should Match "cancel latency"
	}

	It "fails a walker report whose cancel run finished first" {
		$runs = @((New-WalkerRun 8000 125000 40MB 90MB))
		$report = [DiskScanReport]::Build("Walker", $runs, [pscustomobject]@{ cancel_latency_ms = $null }, @{})
		([DiskScanBudget]::Evaluate($report) -join "|") | Should Match "not measured"
	}

	It "scales memory down for trees above a million entries" {
		$run = New-WalkerRun 16000 125000 150MB 280MB
		$run.entries = 2000000
		$report = [DiskScanReport]::Build("Walker", @($run), [pscustomobject]@{ cancel_latency_ms = 50 }, @{})
		@([DiskScanBudget]::Evaluate($report)).Count | Should Be 0
	}

	It "checks the MFT time, reader memory and parity" {
		$runs = @([pscustomobject]@{
				entries = 1000000; elapsed_ms = 4000; entries_per_sec = 250000
				retained_bytes = 40MB; peak_rss_bytes = 120MB; reader_peak_bytes = 80MB
				parity_differences = 2
			})
		$failures = [DiskScanBudget]::Evaluate([DiskScanReport]::Build("Mft", $runs, $null, @{})) -join "|"
		$failures | Should Match "MFT scan"
		$failures | Should Match "reader peak"
		$failures | Should Match "parity"
		$failures | Should Not Match "cancel"
	}
}
