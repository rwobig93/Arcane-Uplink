using module '..\lib\DevIdentity.psm1'

<#
.SYNOPSIS
	Pester spec for the pure parts of scripts/perf/Measure-InputLatency.ps1:
	percentile math, the visible-change threshold and frame diff, the seeded
	ui.json and widgets.json, warm-up bucketing and the fresh data directory
	location. No live app or process.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-InputLatency.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "LatencyStats.Percentile" {
	It "uses nearest-rank over the sorted samples" {
		$values = [double[]]@(50, 10, 40, 20, 30, 60, 80, 70, 100, 90)
		[LatencyStats]::Percentile($values, 50) | Should Be 50
		[LatencyStats]::Percentile($values, 95) | Should Be 100
		[LatencyStats]::Percentile($values, 10) | Should Be 10
	}

	It "returns the only sample for every percentile" {
		[LatencyStats]::Percentile([double[]]@(7), 95) | Should Be 7
	}

	It "returns NaN for no samples" {
		[double]::IsNaN([LatencyStats]::Percentile([double[]]@(), 50)) | Should Be $true
	}
}

Describe "LatencyStats.Summarize" {
	It "reports p50, p95, max and timeouts" {
		$values = [double[]](1..20 | ForEach-Object { $_ * 10 })
		$s = [LatencyStats]::Summarize($values, 2)
		$s.p50Ms | Should Be 100
		$s.p95Ms | Should Be 190
		$s.maxMs | Should Be 200
		$s.clicks | Should Be 20
		$s.timeouts | Should Be 2
	}
}

Describe "visible-change threshold" {
	It "treats a mean difference above 2.5 as visible and 2.5 itself as not" {
		[LatencyStats]::ExceedsThreshold(2.6, 2.5) | Should Be $true
		[LatencyStats]::ExceedsThreshold(2.5, 2.5) | Should Be $false
		[LatencyStats]::ExceedsThreshold(0.0, 2.5) | Should Be $false
	}

	It "computes the per-channel mean difference and skips the alpha byte" {
		$a = [byte[]]@(0, 0, 0, 255, 10, 10, 10, 255)
		$b = [byte[]]@(10, 10, 10, 0, 10, 10, 10, 0)
		[ArcaneUplinkInput.Native]::MeanAbsDiff($a, $b) | Should Be 5
		[ArcaneUplinkInput.Native]::MeanAbsDiff($a, $a) | Should Be 0
	}

	It "treats a size change as a complete difference" {
		[ArcaneUplinkInput.Native]::MeanAbsDiff([byte[]]@(1, 2, 3, 4), [byte[]]@(1, 2)) | Should Be 255
	}
}

Describe "LatencySeed.UiJson" {
	It "selects the wgpu renderer and full motion" {
		$parsed = [LatencySeed]::UiJson($null, "wgpu", "full") | ConvertFrom-Json
		$parsed.renderer | Should Be "gpu"
		$parsed.reduced_motion | Should Be "full"
	}

	It "selects the software renderer for tiny-skia" {
		([LatencySeed]::UiJson($null, "tiny-skia", "full") | ConvertFrom-Json).renderer | Should Be "software"
	}

	It "keeps the operator's other settings and overwrites the two it owns" {
		$existing = '{"version":1,"theme_id":"tron","renderer":"auto","reduced_motion":"reduce"}'
		$parsed = [LatencySeed]::UiJson($existing, "wgpu", "full") | ConvertFrom-Json
		$parsed.theme_id | Should Be "tron"
		$parsed.renderer | Should Be "gpu"
		$parsed.reduced_motion | Should Be "full"
	}
}

Describe "LatencySeed.WidgetsJson" {
	It "seeds one open Full-kind widget window" {
		$parsed = [LatencySeed]::WidgetsJson($true) | ConvertFrom-Json
		@($parsed.widgets).Count | Should Be 1
		$parsed.widgets[0].kind | Should Be "full"
		$parsed.widgets[0].mode | Should Be "window"
		$parsed.widgets[0].open | Should Be $true
		$parsed.keepOpenWhenMainClosed | Should Be $true
	}

	It "seeds no widgets when none is requested" {
		$parsed = [LatencySeed]::WidgetsJson($false) | ConvertFrom-Json
		@($parsed.widgets).Count | Should Be 0
	}
}

Describe "WarmUpBuckets" {
	It "maps elapsed seconds to zero-based one-minute buckets" {
		[WarmUpBuckets]::IndexFor(0) | Should Be 0
		[WarmUpBuckets]::IndexFor(59.9) | Should Be 0
		[WarmUpBuckets]::IndexFor(60) | Should Be 1
		[WarmUpBuckets]::IndexFor(185) | Should Be 3
	}

	It "groups samples per minute with their own percentiles" {
		$samples = @(
			[pscustomobject]@{ elapsedSeconds = 5; latencyMs = 100.0; timedOut = $false },
			[pscustomobject]@{ elapsedSeconds = 30; latencyMs = 300.0; timedOut = $false },
			[pscustomobject]@{ elapsedSeconds = 65; latencyMs = 50.0; timedOut = $false },
			[pscustomobject]@{ elapsedSeconds = 125; latencyMs = 6000.0; timedOut = $true }
		)
		$rows = @([WarmUpBuckets]::Group($samples))
		$rows.Count | Should Be 3
		$rows[0].bucket | Should Be 1
		$rows[0].clicks | Should Be 2
		$rows[0].maxMs | Should Be 300
		$rows[1].p50Ms | Should Be 50
		$rows[2].timeouts | Should Be 1
	}
}

Describe "FreshDataDirectory" {
	It "creates paths under the system temp directory" {
		$path = [FreshDataDirectory]::NewPath()
		[FreshDataDirectory]::IsTemporary($path) | Should Be $true
	}

	It "never accepts the operator's data roots" {
		[FreshDataDirectory]::IsTemporary((Join-Path $env:APPDATA "dev.arcaneuplink.app")) | Should Be $false
		[FreshDataDirectory]::IsTemporary([DevIdentity]::ConfigDirectory()) | Should Be $false
		[FreshDataDirectory]::IsTemporary($env:APPDATA) | Should Be $false
		[FreshDataDirectory]::IsTemporary((Join-Path $env:ProgramData "ArcaneUplink")) | Should Be $false
		[FreshDataDirectory]::IsTemporary("") | Should Be $false
	}
}

Describe "LogCounter.CountMatches" {
	It "counts only matching lines" {
		[LogCounter]::CountMatches([string[]]@("a toast shown", "nothing", "Toast again"), "(?i)toast") | Should Be 2
		[LogCounter]::CountMatches([string[]]@(), "x") | Should Be 0
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
