<#
.SYNOPSIS
	Pester spec for [AgentStartupCheck]::Evaluate (scripts/perf/Measure-WidgetPerf.ps1)
	- defect 3 (2026-09-20 investigation): EnsureAgent used to sleep 3
	seconds and assume the scratch agent it started came up, so a real start
	failure (target\dev-agent\uplink-agent.exe failing against a stale
	scratch data dir with rusqlite_migration's "migration number too high")
	went unnoticed and the run silently measured the in-process fallback
	route instead. Pure decision over already-captured facts - no live
	process.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "AgentStartupCheck.Evaluate" {
	It "reports started when the process has not exited" {
		$result = [AgentStartupCheck]::Evaluate($false, $null, $null)
		$result.started | Should Be $true
		$result.reason | Should Be $null
	}

	It "reports a failure with the fatal log tail and exit code when both are known" {
		$result = [AgentStartupCheck]::Evaluate($true, 1, "migration number is too high")
		$result.started | Should Be $false
		$result.reason | Should Match "exit code 1"
		$result.reason | Should Match "migration number is too high"
	}

	It "reports an unknown exit code honestly rather than a made-up number" {
		$result = [AgentStartupCheck]::Evaluate($true, $null, "some fatal reason")
		$result.started | Should Be $false
		$result.reason | Should Match "unknown exit code"
	}

	It "says so plainly when no fatal log entry explains the exit" {
		$result = [AgentStartupCheck]::Evaluate($true, 1, $null)
		$result.started | Should Be $false
		$result.reason | Should Match "no uplink-agent-fatal.log entry was found"
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
