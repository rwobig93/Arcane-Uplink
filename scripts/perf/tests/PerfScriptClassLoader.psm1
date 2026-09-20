<#
.SYNOPSIS
	Loads the pure, unit-testable PowerShell classes out of a perf harness
	`.ps1` (e.g. Measure-WidgetPerf.ps1's [WidgetCountsParser],
	[RendererCostAnalyzer], [ExternalLoadAnalyzer]) without running that
	script's live-process main body.

.DESCRIPTION
	The perf harness scripts are executable top to bottom - after their
	`#region Classes ... #endregion Classes` block there is a script body
	that discovers/launches/stops real processes and calls
	[ScriptControl]::StopOnFailure (which calls `Exit`) on almost any
	precondition it does not like. Dot-sourcing or `using module`-ing one of
	these scripts directly to get at its classes would therefore either
	launch real processes during a unit test run or `Exit` the whole test
	process the first time a precondition (e.g. "uplink-ui not found") is not
	met.

	Import-PerfScriptClasses instead extracts just the text between the
	script's `#region Classes` and `#endregion Classes` markers, prepends a
	`using module` statement for the shared PerfCommon.psm1 types those
	classes reference ([Logger], [ScriptControl], [UiProcessSampler],
	[MachineState], [ProcessBreakdown]), and writes the result to a scratch
	`.ps1` file that a Pester spec dot-sources. Only class declarations run
	as a result - no top-level executable code - so this is safe to do from
	a unit test with no live app, agent or process tree.

	`using module` must be the first statement of the *file* it appears in
	(see PerfCommon.psm1's own doc comment on why), which is why this
	function writes a fresh temp file per call rather than trying to `using
	module` from inside an already-running script or module.

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/tests/PerfScriptClassLoader.psm1 (item 8-1/8-2
	follow-up: widget perf harness methodology fixes, 2026-09-20)
#>

function Import-PerfScriptClasses {
	[CmdletBinding()]
	param(
		# Absolute (or resolvable) path to the harness .ps1 to pull classes
		# from, e.g. scripts/perf/Measure-WidgetPerf.ps1.
		[Parameter(Mandatory = $true)]
		[string]$ScriptPath,

		# Absolute (or resolvable) path to PerfCommon.psm1, imported via
		# `using module` in the generated scratch file so the extracted
		# classes' references to [Logger] etc. resolve.
		[Parameter(Mandatory = $true)]
		[string]$ModulePath
	)

	$resolvedScript = (Resolve-Path $ScriptPath).Path
	$resolvedModule = (Resolve-Path $ModulePath).Path

	$content = Get-Content -Path $resolvedScript -Raw
	$match = [regex]::Match($content, "(?s)#region Classes\r?\n(.*?)#endregion Classes")
	if (-not $match.Success) {
		throw "Import-PerfScriptClasses: no '#region Classes' / '#endregion Classes' block found in $resolvedScript - has the marker been renamed or removed?"
	}
	$classSource = $match.Groups[1].Value

	$scratchDir = Join-Path ([System.IO.Path]::GetTempPath()) "arcane-uplink-perf-tests"
	New-Item -ItemType Directory -Force -Path $scratchDir | Out-Null
	$scratchPath = Join-Path $scratchDir "PerfScriptClasses-$([guid]::NewGuid().ToString('N')).ps1"

	$generated = "using module '$resolvedModule'`r`n" + $classSource
	[System.IO.File]::WriteAllText($scratchPath, $generated, (New-Object System.Text.UTF8Encoding($false)))
	return $scratchPath
}

Export-ModuleMember -Function Import-PerfScriptClasses
