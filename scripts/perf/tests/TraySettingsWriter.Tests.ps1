<#
.SYNOPSIS
	Pester spec for [TraySettingsWriter] and [WidgetRunPreflight]
	(scripts/perf/Measure-WidgetPerf.ps1): the tray.json content that makes the
	app's close guard hide the main window, and the feed-route classification
	recorded with each run. Pure logic - no live app or filesystem state of the
	operator's.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "TraySettingsWriter.EnabledJson" {
	It "enables close-to-tray in the camelCase shape the host reads" {
		$parsed = [TraySettingsWriter]::EnabledJson() | ConvertFrom-Json
		$parsed.version | Should Be 1
		$parsed.closeToTrayEnabled | Should Be $true
		$parsed.hiddenAtUpdateExit | Should Be $false
	}
}

Describe "TraySettingsWriter.EnableCloseToTray" {
	It "writes tray.json without a byte-order mark and restores a missing original by removing it" {
		$dir = Join-Path ([System.IO.Path]::GetTempPath()) "arcane-uplink-perf-tests\tray-$([guid]::NewGuid().ToString('N'))"
		$path = Join-Path $dir "tray.json"
		try {
			$writer = [TraySettingsWriter]::new($path)
			$writer.Backup()
			$writer.EnableCloseToTray()
			$bytes = [System.IO.File]::ReadAllBytes($path)
			$bytes[0] | Should Be ([byte][char]"{")
			$writer.Restore()
			(Test-Path $path) | Should Be $false
		}
		finally {
			Remove-Item -Path $dir -Recurse -Force -ErrorAction SilentlyContinue
		}
	}
}

Describe "WidgetRunPreflight.FeedRoute" {
	It "prefers the installed service over a console agent" {
		[WidgetRunPreflight]::FeedRoute($true, $true) | Should Be "service-agent"
	}

	It "reports a console agent when only a process is running" {
		[WidgetRunPreflight]::FeedRoute($false, $true) | Should Be "console-agent"
	}

	It "reports the in-process fallback when no agent is running" {
		[WidgetRunPreflight]::FeedRoute($false, $false) | Should Be "fallback"
	}
}

Describe "WidgetKindSizes" {
	It "covers every widget kind the script accepts" {
		foreach ($kind in @("full", "compact-horizontal", "compact-vertical", "gauges", "per-core", "network-map", "memory-grid")) {
			[WidgetKindSizes]::Sizes.ContainsKey($kind) | Should Be $true
		}
	}
}

Remove-Item $classesPath -Force -ErrorAction SilentlyContinue
