<#
.SYNOPSIS
	Pester spec for [FileBackupPlan]::RestoreAction (scripts/perf/Measure-WidgetPerf.ps1)
	- the pure restore decision [FileBackup] uses for both widgets.json and
	`<app config dir>/tray.json` (defect 1, 2026-09-20 investigation: enabling
	close-to-tray over CDP now persists to tray.json, via
	ui/src-tauri/src/tray_settings.rs, where it used to be a webview-only
	localStorage preference this script's own change never touched - every
	run was silently leaving the operator with close-to-tray enabled). Pure
	decision over two booleans - no live filesystem.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "FileBackupPlan.RestoreAction" {
	It "restores from the backup when an original existed and a file is present now" {
		[FileBackupPlan]::RestoreAction($true, $true) | Should Be "restore"
	}

	It "still restores from the backup when an original existed but nothing is at the path now (this run's own write never happened)" {
		[FileBackupPlan]::RestoreAction($true, $false) | Should Be "restore"
	}

	It "removes the file when no original existed but this run left one behind" {
		[FileBackupPlan]::RestoreAction($false, $true) | Should Be "remove"
	}

	It "does nothing when no original existed and nothing is there now" {
		[FileBackupPlan]::RestoreAction($false, $false) | Should Be "noop"
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
