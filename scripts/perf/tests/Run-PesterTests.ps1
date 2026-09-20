<#
.SYNOPSIS
	Runs every Pester spec in this directory and exits non-zero on any
	failure - the entry point `cargo xtask test` (xtask/src/main.rs) shells
	out to, so this suite runs with everything else instead of being a step
	no automated runner ever exercises.

.DESCRIPTION
	Windows-only, like the perf harness scripts these specs exercise
	(scripts/perf/README.md): `cargo xtask test` also runs on Linux (in
	Docker - see docker/**), which has no Pester and no business treating
	its absence as a failure. If the `Pester` module is not installed, this
	script logs why and exits 0 (skip, not fail) rather than either
	installing a module as a side effect of a test run or failing a
	platform that was never able to run these specs in the first place.
	`cargo xtask test` itself additionally skips calling this script at all
	when no PowerShell interpreter can be found (expected on Linux), so the
	module-missing skip here mainly covers a Windows machine that has
	PowerShell but has not installed Pester.

	Uses whatever Pester version is available - the specs are written
	against Windows PowerShell's built-in Pester 3.x syntax (`Should Be`,
	not v5's `Should -Be`), which also runs unchanged under later 3.x/4.x
	installs. `Invoke-Pester`'s first positional parameter is `-Script` in
	3.x/4.x and `-Path` in 5.x; passed positionally here so this keeps
	working if a host machine has 5.x installed instead.
#>
[CmdletBinding()]
param()

$pester = Get-Module -ListAvailable -Name Pester | Sort-Object Version -Descending | Select-Object -First 1
if (-not $pester) {
	Write-Host "scripts/perf/tests: Pester module not found - skipping (install it with 'Install-Module Pester -Scope CurrentUser' to run these specs locally)" -ForegroundColor Yellow
	exit 0
}

Import-Module Pester -RequiredVersion $pester.Version -Force

$result = Invoke-Pester $PSScriptRoot -PassThru
if (-not $result) {
	Write-Host "scripts/perf/tests: Invoke-Pester returned no result object - treating as a failure rather than a silent pass" -ForegroundColor Red
	exit 1
}
if ($result.FailedCount -gt 0) {
	Write-Host "scripts/perf/tests: $($result.FailedCount) of $($result.TotalCount) Pester test(s) failed" -ForegroundColor Red
	exit 1
}
Write-Host "scripts/perf/tests: all $($result.TotalCount) Pester test(s) passed" -ForegroundColor Green
exit 0
