<#
.SYNOPSIS
	Pester spec for the pure parts of scripts/perf/Measure-StoreWriterBisect.ps1:
	the bench output parser, the median and the report summary and table. No
	worktree, build or bench run.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-StoreWriterBisect.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

$benchOutput = @"

running 1 test
bench_writer [per tick]: 7200000 writes (2000 series x 3600 simulated seconds, Cadence { seconds_per_commit: 1, checkpoint: false }) in 1044.5s wall-clock (6894 rows/s) => 29.0139% of a simulated 3600s hour (budget: 2%)
bench_writer [per tick]: process 1045.00s cpu (92.00s user + 953.00s kernel) => 29.0278% of a simulated 3600s hour; wrote 103424.0 MiB to storage; db 179.2 MiB + wal 4.0 MiB at the end
test writer_sustains_2000_series_per_second_under_two_percent_cpu_budget ... FAILED
bench_writer [5 s window]: 7200000 writes (2000 series x 3600 simulated seconds, Cadence { seconds_per_commit: 5, checkpoint: true }) in 510.25ms wall-clock (14111111 rows/s) => 0.0142% of a simulated 3600s hour (budget: 2%)
bench_writer [5 s window]: process 0.50s cpu (0.20s user + 0.30s kernel) => 0.0139% of a simulated 3600s hour; wrote 512.5 MiB to storage; db 150.0 MiB + wal 8.5 MiB at the end
"@

function New-Run([string]$ref, [double]$proxy, [double]$written, [double]$loadBefore) {
	return [pscustomobject]@{
		ref        = $ref
		repeat     = 1
		loadBefore = $loadBefore
		loadDuring = 50
		cadences   = @([pscustomobject]@{
				label = "per tick"; proxyPercent = $proxy; cpuPercent = $proxy; userSeconds = 1
				kernelSeconds = 2; writtenMiB = $written; dbMiB = 100
			})
	}
}

Describe "BenchOutputParser.Parse" {
	It "reads both cadences" {
		$records = [BenchOutputParser]::Parse($benchOutput)
		@($records).Count | Should Be 2
		(@($records | ForEach-Object { $_.label }) -join "|") | Should Be "5 s window|per tick"
	}

	It "reads the wall-clock and process figures of a cadence" {
		$tick = [BenchOutputParser]::Parse($benchOutput) | Where-Object { $_.label -eq "per tick" }
		$tick.writes | Should Be 7200000
		$tick.wallSeconds | Should Be 1044.5
		$tick.proxyPercent | Should Be 29.0139
		$tick.userSeconds | Should Be 92
		$tick.kernelSeconds | Should Be 953
		$tick.cpuPercent | Should Be 29.0278
		$tick.writtenMiB | Should Be 103424
		$tick.dbMiB | Should Be 179.2
		$tick.walMiB | Should Be 4
	}

	It "converts sub-second wall-clock durations" {
		$window = [BenchOutputParser]::Parse($benchOutput) | Where-Object { $_.label -eq "5 s window" }
		$window.wallSeconds | Should Be 0.51025
		$window.writtenMiB | Should Be 512.5
	}

	It "omits a cadence whose process line is missing" {
		$firstLineOnly = ($benchOutput -split "\r?\n" | Where-Object { $_ -match "wall-clock" }) -join "`n"
		@([BenchOutputParser]::Parse($firstLineOnly)).Count | Should Be 0
	}

	It "returns nothing for unrelated output" {
		@([BenchOutputParser]::Parse("running 0 tests`ntest result: ok.")).Count | Should Be 0
	}
}

Describe "BisectStats.Median" {
	It "takes the middle value of an odd count" {
		[BisectStats]::Median([double[]]@(3, 1, 2)) | Should Be 2
	}

	It "averages the two middle values of an even count" {
		[BisectStats]::Median([double[]]@(1, 2, 3, 10)) | Should Be 2.5
	}
}

Describe "BisectReport" {
	It "summarises each ref and cadence by median" {
		$runs = @((New-Run "main" 29 1000 40), (New-Run "main" 31 3000 60), (New-Run "main" 30 2000 50), (New-Run "old" 5 100 10))
		$report = [BisectReport]::Build(@("main", "old"), $runs, @{ hostname = "test" })
		$report.summary["main"]["per tick"].proxyPercent | Should Be 30
		$report.summary["main"]["per tick"].writtenMiB | Should Be 2000
		$report.summary["main"]["per tick"].loadBefore | Should Be 50
		$report.summary["main"]["per tick"].runs | Should Be 3
		$report.summary["old"]["per tick"].proxyPercent | Should Be 5
		$report.machine.hostname | Should Be "test"
	}

	It "renders one table row per ref and cadence" {
		$runs = @((New-Run "main" 29 1000 40), (New-Run "old" 5 100 10))
		$lines = [BisectReport]::Markdown([BisectReport]::Build(@("main", "old"), $runs, @{})) -split "`n"
		$lines.Count | Should Be 4
		$lines[2] | Should Match "^\| main \| per tick \| 1 \| 29 "
		$lines[3] | Should Match "^\| old \| per tick \| 1 \| 5 "
	}
}

Describe "BisectRunner.SafeName" {
	It "makes a ref usable as a directory name" {
		[BisectRunner]::SafeName("17472ce^") | Should Be "17472ce"
		[BisectRunner]::SafeName("feat/x y") | Should Be "feat-x-y"
	}
}
