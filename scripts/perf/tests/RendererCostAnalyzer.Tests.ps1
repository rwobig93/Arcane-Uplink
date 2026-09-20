<#
.SYNOPSIS
	Pester spec for [RendererCostAnalyzer] (scripts/perf/Measure-WidgetPerf.ps1)
	- the direct per-renderer measurement that replaced the noise-dominated
	tree-difference marginal as the primary per-widget metric (2026-09-20
	methodology fix). Pure logic, synthetic process rows - no live app.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

function New-ProcessRow([string]$role, [int]$processId, [double]$privateMb, [double]$cpu) {
	return [pscustomobject]@{
		pid                 = $processId
		role                = $role
		bornDuringWindow    = $false
		cpuSeconds          = 0
		cpuPercentOfOneCore = $cpu
		rssMb               = 0
		privateMb           = $privateMb
	}
}

Describe "RendererCostAnalyzer.RendererRows" {
	It "keeps only renderer-role rows" {
		$processes = @(
			(New-ProcessRow "host" 1 50.0 0.5),
			(New-ProcessRow "browser" 2 30.0 0.2),
			(New-ProcessRow "gpu-process" 3 60.0 1.0),
			(New-ProcessRow "renderer" 4 40.0 0.3),
			(New-ProcessRow "renderer" 5 42.0 0.4)
		)
		$result = [RendererCostAnalyzer]::RendererRows($processes)
		$result.Count | Should Be 2
		($result | ForEach-Object { $_.pid }) | Should Be @(4, 5)
	}

	It "returns an empty array for null/empty input" {
		$result = [RendererCostAnalyzer]::RendererRows($null)
		$result.Count | Should Be 0
	}
}

Describe "RendererCostAnalyzer.AssertExpectedRendererCount" {
	It "returns true when renderer count is exactly N+1" {
		$rows = @((New-ProcessRow "renderer" 1 40 0.3), (New-ProcessRow "renderer" 2 41 0.3))
		[RendererCostAnalyzer]::AssertExpectedRendererCount($rows, 1, 1) | Should Be $true
	}

	It "returns false and does not throw when the count does not match N+1" {
		$rows = @((New-ProcessRow "renderer" 1 40 0.3))
		{ [RendererCostAnalyzer]::AssertExpectedRendererCount($rows, 1, 1) } | Should Not Throw
		[RendererCostAnalyzer]::AssertExpectedRendererCount($rows, 1, 1) | Should Be $false
	}

	It "N=0 expects exactly one renderer (the hidden main window)" {
		$rows = @((New-ProcessRow "renderer" 1 40 0.3))
		[RendererCostAnalyzer]::AssertExpectedRendererCount($rows, 0, 1) | Should Be $true
		$tooMany = @((New-ProcessRow "renderer" 1 40 0.3), (New-ProcessRow "renderer" 2 41 0.3))
		[RendererCostAnalyzer]::AssertExpectedRendererCount($tooMany, 0, 1) | Should Be $false
	}
}

Describe "RendererCostAnalyzer.PerRendererReadings" {
	It "tags each reading with the count it came from" {
		$rows = @((New-ProcessRow "renderer" 1 40 0.3), (New-ProcessRow "renderer" 2 41 0.4))
		$readings = [RendererCostAnalyzer]::PerRendererReadings($rows, 2)
		$readings.Count | Should Be 2
		($readings | ForEach-Object { $_.count }) | Should Be @(2, 2)
		($readings | ForEach-Object { $_.privateMb }) | Should Be @(40, 41)
		($readings | ForEach-Object { $_.cpuPercentOfOneCore }) | Should Be @(0.3, 0.4)
	}
}

Describe "RendererCostAnalyzer.Summarize" {
	It "computes median, min and max across readings" {
		$readings = @(
			[pscustomobject]@{ privateMb = 36.0 },
			[pscustomobject]@{ privateMb = 40.0 },
			[pscustomobject]@{ privateMb = 46.0 }
		)
		$summary = [RendererCostAnalyzer]::Summarize($readings, "privateMb")
		$summary.median | Should Be 40.0
		$summary.min | Should Be 36.0
		$summary.max | Should Be 46.0
		$summary.count | Should Be 3
	}

	It "averages the two middle values for an even-sized set" {
		$readings = @(
			[pscustomobject]@{ privateMb = 10.0 },
			[pscustomobject]@{ privateMb = 20.0 },
			[pscustomobject]@{ privateMb = 30.0 },
			[pscustomobject]@{ privateMb = 40.0 }
		)
		$summary = [RendererCostAnalyzer]::Summarize($readings, "privateMb")
		$summary.median | Should Be 25.0
	}

	It "returns null median/min/max and count 0 for an empty pool - never a passing 0" {
		$summary = [RendererCostAnalyzer]::Summarize(@(), "privateMb")
		$summary.count | Should Be 0
		$summary.median | Should Be $null
		$summary.min | Should Be $null
		$summary.max | Should Be $null
	}

	It "ignores null property values rather than treating them as 0" {
		$readings = @(
			[pscustomobject]@{ privateMb = 40.0 },
			[pscustomobject]@{ privateMb = $null }
		)
		$summary = [RendererCostAnalyzer]::Summarize($readings, "privateMb")
		$summary.count | Should Be 1
		$summary.median | Should Be 40.0
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
