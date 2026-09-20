<#
.SYNOPSIS
	Pester spec for [InstancePrecondition] (scripts/perf/Measure-WidgetPerf.ps1)
	- the "another uplink-ui is already running" abort decision added to fix
	the process-identity defect a 2026-09-19 diagnostic investigation found:
	the old [WidgetProcessController]::StopUi force-killed every uplink-ui/
	Arcane Uplink process on the machine regardless of who started it. Pure
	decision over an already-fetched process list - no live process tree.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "InstancePrecondition.Evaluate" {
	It "does not require aborting when nothing is already running (empty array)" {
		$result = [InstancePrecondition]::Evaluate(@())
		$result.mustAbort | Should Be $false
		$result.message | Should Be $null
	}

	It "does not require aborting when nothing is already running (`$null)" {
		$result = [InstancePrecondition]::Evaluate($null)
		$result.mustAbort | Should Be $false
	}

	It "requires aborting - and names the PID - when one instance is already running" {
		$existing = @([pscustomobject]@{ Id = 4242 })
		$result = [InstancePrecondition]::Evaluate($existing)
		$result.mustAbort | Should Be $true
		$result.message | Should Match "4242"
	}

	It "names every PID when more than one matching process is already running" {
		$existing = @([pscustomobject]@{ Id = 111 }, [pscustomobject]@{ Id = 222 })
		$result = [InstancePrecondition]::Evaluate($existing)
		$result.mustAbort | Should Be $true
		$result.message | Should Match "111"
		$result.message | Should Match "222"
	}

	It "tells the operator to close it first rather than describing a kill/force action" {
		$existing = @([pscustomobject]@{ Id = 4242 })
		$result = [InstancePrecondition]::Evaluate($existing)
		$result.message | Should Match "close it first"
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
