using module '..\PerfCommon.psm1'

<#
.SYNOPSIS
	Pester spec for the pure parts of the UI perf harnesses
	(Measure-FramePacing.ps1, Measure-UiPerf.ps1): probe JSON parsing, budget
	verdicts, config patching and byte-identical config restore.
#>

$probeJson = @'
{
  "version": 1,
  "elapsedSeconds": 72.5,
  "measuredSeconds": 62.5,
  "frames": 3740,
  "intervalsSampled": 3739,
  "p50Ms": 16.6,
  "p95Ms": 18.2,
  "p99Ms": 24.9,
  "maxMs": 61.3,
  "missedFrames": 40
}
'@

Describe "FramePacingSummary.Parse" {
	It "reads every pacing field and derives the missed percentage" {
		$summary = [FramePacingSummary]::Parse($probeJson)
		$summary.p50Ms | Should Be 16.6
		$summary.maxMs | Should Be 61.3
		$summary.missedPercent | Should Be 1.07
	}

	It "reports no misses when no intervals were sampled" {
		$empty = $probeJson -replace '"intervalsSampled": 3739', '"intervalsSampled": 0' -replace '"missedFrames": 40', '"missedFrames": 0'
		[FramePacingSummary]::Parse($empty).missedPercent | Should Be 0
	}

	It "rejects a summary that lacks a field the harness reads" {
		$broken = $probeJson -replace '"p99Ms": 24.9,', ''
		{ [FramePacingSummary]::Parse($broken) } | Should Throw "p99Ms"
	}

	It "rejects text that is not JSON" {
		{ [FramePacingSummary]::Parse("not json") } | Should Throw
	}
}

Describe "FramePacingSummary.Delta" {
	It "is loaded minus baseline for each figure" {
		$baseline = [FramePacingSummary]::Parse($probeJson)
		$loaded = [FramePacingSummary]::Parse(($probeJson -replace '"p95Ms": 18.2', '"p95Ms": 20.2' -replace '"maxMs": 61.3', '"maxMs": 50.3'))
		$delta = [FramePacingSummary]::Delta($baseline, $loaded)
		$delta.p95Ms | Should Be 2
		($delta.maxMs -eq -11) | Should Be $true
		$delta.p50Ms | Should Be 0
	}
}

Describe "UiBudget" {
	It "passes at or under the budget and fails over it" {
		[UiBudget]::Verdict(15.0, 15.0) | Should Be "PASS"
		[UiBudget]::Verdict(15.01, 15.0) | Should Be "FAIL"
	}

	It "never reports a state that was not measured as a pass" {
		[UiBudget]::Verdict($null, 15.0) | Should Be "NOT MEASURED"
	}

	It "builds the three budget rows from visible and hidden results" {
		$visible = [pscustomobject]@{ cpuPercentOfOneCore = 3.2; peakRssMb = 410.0 }
		$hidden = [pscustomobject]@{ cpuPercentOfOneCore = 0.4 }
		$rows = [UiBudget]::Rows($visible, $hidden)
		$rows.Count | Should Be 3
		$rows[0].verdict | Should Be "PASS"
		$rows[1].verdict | Should Be "FAIL"
		$rows[2].verdict | Should Be "PASS"
	}

	It "marks every row not measured when neither state was sampled" {
		$rows = [UiBudget]::Rows($null, $null)
		@($rows | Where-Object { $_.verdict -eq "NOT MEASURED" }).Count | Should Be 3
	}
}

Describe "UiRunConfig" {
	It "sets the theme and motion and keeps every other ui.json setting" {
		$existing = '{"version":1,"theme_id":"glass","reduced_motion":"auto","renderer":"auto","network_rate_unit":"bits"}'
		$patched = [UiRunConfig]::PatchUiJson($existing, "tron", "full") | ConvertFrom-Json
		$patched.theme_id | Should Be "tron"
		$patched.reduced_motion | Should Be "full"
		$patched.renderer | Should Be "auto"
		$patched.network_rate_unit | Should Be "bits"
	}

	It "adds the keys when ui.json had none, and starts from defaults when absent" {
		$patched = [UiRunConfig]::PatchUiJson($null, "arcane", "auto") | ConvertFrom-Json
		$patched.theme_id | Should Be "arcane"
		$patched.reduced_motion | Should Be "auto"
	}

	It "writes tray.json with close-to-tray set as asked" {
		([UiRunConfig]::TrayJson($true) | ConvertFrom-Json).closeToTrayEnabled | Should Be $true
		([UiRunConfig]::TrayJson($false) | ConvertFrom-Json).closeToTrayEnabled | Should Be $false
	}

	It "writes an empty widget list" {
		@(([UiRunConfig]::EmptyWidgetsJson() | ConvertFrom-Json).widgets).Count | Should Be 0
	}
}

Describe "ConfigFileGuard" {
	$dir = Join-Path ([System.IO.Path]::GetTempPath()) "uplink-config-guard-$([guid]::NewGuid().ToString('N'))"
	New-Item -ItemType Directory -Force -Path $dir | Out-Null

	It "restores an existing file byte-identically, including a byte-order mark and CRLF" {
		$path = Join-Path $dir "existing.json"
		[System.IO.File]::WriteAllBytes($path, [byte[]](0xEF, 0xBB, 0xBF, 0x7B, 0x0D, 0x0A, 0x7D))
		$before = [ConfigFileGuard]::Hash($path)
		$guard = [ConfigFileGuard]::new($path)
		$guard.Backup()
		$guard.WriteText('{"changed":true}')
		$guard.MatchesOriginal() | Should Be $false
		$guard.Restore()
		[ConfigFileGuard]::Hash($path) | Should Be $before
		$guard.MatchesOriginal() | Should Be $true
		Test-Path "$path.perf-backup" | Should Be $false
	}

	It "removes a file the run created when none existed before" {
		$path = Join-Path $dir "created.json"
		$guard = [ConfigFileGuard]::new($path)
		$guard.Backup()
		$guard.WriteText("{}")
		Test-Path $path | Should Be $true
		$guard.Restore()
		Test-Path $path | Should Be $false
		$guard.MatchesOriginal() | Should Be $true
	}

	It "writes without a byte-order mark" {
		$path = Join-Path $dir "nobom.json"
		$guard = [ConfigFileGuard]::new($path)
		$guard.WriteText("{}")
		[System.IO.File]::ReadAllBytes($path)[0] | Should Be 0x7B
	}

	Remove-Item -Path $dir -Recurse -Force -ErrorAction SilentlyContinue
}

Describe "UiLauncher.RouteArguments" {
	It "passes the route to the app's --route argument" {
		[UiLauncher]::RouteArguments("overview") -join " " | Should Be "--route overview"
		[UiLauncher]::RouteArguments("software") -join " " | Should Be "--route software"
	}

	It "rejects a route the app would not accept" {
		{ [UiLauncher]::RouteArguments("installs") } | Should Throw "unknown route"
	}
}

Describe "perf harness parameters" {
	function Get-ScriptParameter([string]$script, [string]$name) {
		$path = Join-Path (Split-Path $PSScriptRoot -Parent) $script
		$ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$null, [ref]$null)
		return $ast.ParamBlock.Parameters | Where-Object { $_.Name.VariablePath.UserPath -eq $name }
	}

	It "Measure-UiPerf -Route defaults to resources and accepts exactly the launcher's route ids" {
		$param = Get-ScriptParameter "Measure-UiPerf.ps1" "Route"
		$param.DefaultValue.Value | Should Be "resources"
		$validate = $param.Attributes | Where-Object { $_.TypeName.Name -eq "ValidateSet" }
		$allowed = @($validate.PositionalArguments | ForEach-Object { $_.Value })
		($allowed | Sort-Object) -join "," | Should Be (([UiLauncher]::RouteIds | Sort-Object) -join ",")
	}

	It "both agent harnesses take an integer -AttachPid" {
		foreach ($script in "Measure-AgentPerf.ps1", "Measure-AgentThreadCpu.ps1") {
			$param = Get-ScriptParameter $script "AttachPid"
			$param.StaticType.Name | Should Be "Int32"
		}
	}
}
