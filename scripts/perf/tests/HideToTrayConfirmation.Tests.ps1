<#
.SYNOPSIS
	Pester spec for [HideToTrayConfirmation]::Evaluate (scripts/perf/Measure-WidgetPerf.ps1)
	- the confirmation defect 2 (2026-09-20 investigation) fixed: Win32's
	DestroyWindow hides a window before destroying it, so a window on its way
	out during a real app quit transiently satisfies the old "handle exists,
	IsWindowVisible false" check too. Pure decision over five booleans - no
	live window.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "HideToTrayConfirmation.Evaluate" {
	It "confirms a genuinely hidden window (alive, valid, same handle, still invisible)" {
		$result = [HideToTrayConfirmation]::Evaluate($true, $true, $true, $true, $true)
		$result.confirmed | Should Be $true
		$result.reason | Should Be $null
	}

	It "refuses to confirm when the process exited during the settle delay" {
		$result = [HideToTrayConfirmation]::Evaluate($false, $true, $true, $true, $true)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "exited during the settle delay"
	}

	It "refuses to confirm when Win32 IsWindow says the handle was destroyed - the DestroyWindow race this check exists to catch" {
		$result = [HideToTrayConfirmation]::Evaluate($true, $true, $true, $true, $false)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "IsWindow"
	}

	It "refuses to confirm when the window can no longer be found on re-check" {
		$result = [HideToTrayConfirmation]::Evaluate($true, $false, $false, $false, $true)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "same handle"
	}

	It "refuses to confirm when a different handle is found under the same title" {
		$result = [HideToTrayConfirmation]::Evaluate($true, $true, $false, $true, $true)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "same handle"
	}

	It "refuses to confirm when the window became visible again on re-check" {
		$result = [HideToTrayConfirmation]::Evaluate($true, $true, $true, $false, $true)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "visible again"
	}

	It "checks process-alive before every other signal" {
		# Every other input claims a healthy hide, but the process is gone -
		# must never confirm on stale/inconsistent inputs just because most
		# signals look fine.
		$result = [HideToTrayConfirmation]::Evaluate($false, $true, $true, $true, $false)
		$result.confirmed | Should Be $false
		$result.reason | Should Match "exited during the settle delay"
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
