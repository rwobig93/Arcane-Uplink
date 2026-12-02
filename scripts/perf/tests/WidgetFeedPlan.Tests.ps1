<#
.SYNOPSIS
	Pester spec for [WidgetFeedPlan] and the mode/feed handling of
	[WidgetConfigWriter] (scripts/perf/Measure-WidgetPerf.ps1): which feed and
	window-mode combinations the harness can produce, and the widgets.json it
	generates for each mode. Pure logic - no live app, service or process.
#>

$moduleRoot = Split-Path -Parent $PSScriptRoot
Import-Module (Join-Path $PSScriptRoot "PerfScriptClassLoader.psm1") -Force
$classesPath = Import-PerfScriptClasses `
	-ScriptPath (Join-Path $moduleRoot "Measure-WidgetPerf.ps1") `
	-ModulePath (Join-Path $moduleRoot "PerfCommon.psm1")
. $classesPath

Describe "WidgetFeedPlan.Evaluate Agent" {
	It "uses a running agent as is" {
		$plan = [WidgetFeedPlan]::Evaluate("Agent", $false, $true, $true)
		$plan.canRun | Should Be $true
		$plan.startScratchAgent | Should Be $false
		$plan.endpointOverride | Should BeNullOrEmpty
	}

	It "starts a scratch agent for a debug UI when none runs" {
		$plan = [WidgetFeedPlan]::Evaluate("Agent", $true, $false, $true)
		$plan.canRun | Should Be $true
		$plan.startScratchAgent | Should Be $true
	}

	It "refuses a release UI with no agent, because it rejects a plain console agent" {
		$plan = [WidgetFeedPlan]::Evaluate("Agent", $false, $false, $true)
		$plan.canRun | Should Be $false
		$plan.reason | Should Match "privileged"
	}

	It "refuses when no agent runs and -SkipAgent forbids starting one" {
		$plan = [WidgetFeedPlan]::Evaluate("Agent", $true, $false, $false)
		$plan.canRun | Should Be $false
		$plan.reason | Should Match "SkipAgent"
	}
}

Describe "WidgetFeedPlan.Evaluate Fallback" {
	It "runs a release UI on the fallback when no agent is running" {
		$plan = [WidgetFeedPlan]::Evaluate("Fallback", $false, $false, $true)
		$plan.canRun | Should Be $true
		$plan.startScratchAgent | Should Be $false
		$plan.endpointOverride | Should BeNullOrEmpty
	}

	It "refuses a release UI while an agent is running" {
		$plan = [WidgetFeedPlan]::Evaluate("Fallback", $false, $true, $true)
		$plan.canRun | Should Be $false
		$plan.reason | Should Match "Fallback"
	}

	It "points a debug UI at an unreachable endpoint even with an agent running" {
		$plan = [WidgetFeedPlan]::Evaluate("Fallback", $true, $true, $true)
		$plan.canRun | Should Be $true
		$plan.endpointOverride | Should Match "pipe.arcane-uplink-perf-nofeed-"
	}

	It "never starts a scratch agent" {
		[WidgetFeedPlan]::Evaluate("Fallback", $true, $false, $true).startScratchAgent | Should Be $false
	}
}

Describe "WidgetConfigWriter.ModeJson" {
	It "maps every accepted spelling to the host's camelCase mode" {
		[WidgetConfigWriter]::ModeJson("window") | Should Be "window"
		[WidgetConfigWriter]::ModeJson("always-on-top") | Should Be "alwaysOnTop"
		[WidgetConfigWriter]::ModeJson("AlwaysOnTop") | Should Be "alwaysOnTop"
		[WidgetConfigWriter]::ModeJson("on-desktop") | Should Be "onDesktop"
		[WidgetConfigWriter]::ModeJson("OnDesktop") | Should Be "onDesktop"
	}

	It "rejects an unknown mode" {
		{ [WidgetConfigWriter]::ModeJson("floating") } | Should Throw "unknown widget mode"
	}
}

Describe "WidgetConfigWriter.WriteWidgets" {
	It "writes N widgets of the requested mode without a byte-order mark and restores a missing original" {
		$dir = Join-Path ([System.IO.Path]::GetTempPath()) "arcane-uplink-perf-tests\widgets-$([guid]::NewGuid().ToString('N'))"
		$path = Join-Path $dir "widgets.json"
		try {
			$writer = [WidgetConfigWriter]::new($path)
			$writer.Backup()
			$writer.WriteWidgets("full", "on-desktop", 3)
			([System.IO.File]::ReadAllBytes($path))[0] | Should Be ([byte][char]"{")
			$parsed = Get-Content -Path $path -Raw | ConvertFrom-Json
			@($parsed.widgets).Count | Should Be 3
			$parsed.widgets[0].mode | Should Be "onDesktop"
			$parsed.widgets[2].id | Should Be "perf-2"
			$writer.WriteWidgets("full", "always-on-top", 0)
			@((Get-Content -Path $path -Raw | ConvertFrom-Json).widgets).Count | Should Be 0
			$writer.Restore()
			(Test-Path $path) | Should Be $false
		}
		finally {
			Remove-Item -Path $dir -Recurse -Force -ErrorAction SilentlyContinue
		}
	}

	It "restores an existing file byte-identically" {
		$dir = Join-Path ([System.IO.Path]::GetTempPath()) "arcane-uplink-perf-tests\widgets-$([guid]::NewGuid().ToString('N'))"
		$path = Join-Path $dir "widgets.json"
		try {
			New-Item -ItemType Directory -Force -Path $dir | Out-Null
			[System.IO.File]::WriteAllBytes($path, [byte[]](123, 13, 10, 32, 125))
			$before = (Get-FileHash -Path $path).Hash
			$writer = [WidgetConfigWriter]::new($path)
			$writer.Backup()
			$writer.WriteWidgets("gauges", "window", 1)
			$writer.Restore()
			(Get-FileHash -Path $path).Hash | Should Be $before
		}
		finally {
			Remove-Item -Path $dir -Recurse -Force -ErrorAction SilentlyContinue
		}
	}
}
