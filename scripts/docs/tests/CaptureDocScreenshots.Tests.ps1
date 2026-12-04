<#
.SYNOPSIS
	Pester spec for [ShotPlan] (scripts/docs/Capture-DocScreenshots.ps1): the
	launch group key and the uiState merge into a parsed ui.json. Pure logic -
	no app, window or config directory.
#>

$scriptPath = Join-Path (Split-Path -Parent $PSScriptRoot) "Capture-DocScreenshots.ps1"
$content = Get-Content -Path $scriptPath -Raw
$match = [regex]::Match($content, "(?s)class ShotPlan \{.*?\r?\n\}\r?\n")
if (-not $match.Success) {
	throw "no 'class ShotPlan' block found in $scriptPath"
}
Invoke-Expression $match.Value

function New-Entry([string]$json) {
	return $json | ConvertFrom-Json
}

Describe "ShotPlan.GroupKey" {
	It "gives entries with different uiState different keys" {
		$plain = New-Entry '{ "name": "a" }'
		$seeded = New-Entry '{ "name": "b", "uiState": { "resources.live.cores_open": true } }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($seeded, "glass"))
	}

	It "gives entries with the same uiState the same key" {
		$a = New-Entry '{ "name": "a", "uiState": { "k": true } }'
		$b = New-Entry '{ "name": "b", "uiState": { "k": true } }'
		[ShotPlan]::GroupKey($a, "glass") | Should Be ([ShotPlan]::GroupKey($b, "glass"))
	}

	It "still separates by theme" {
		$entry = New-Entry '{ "name": "a" }'
		[ShotPlan]::GroupKey($entry, "glass") | Should Not Be ([ShotPlan]::GroupKey($entry, "dark"))
	}
}

Describe "ShotPlan.ApplyUiState" {
	It "adds the seed to an existing ui_state object" {
		$ui = New-Entry '{ "theme_id": "glass", "ui_state": { "other": 1 } }'
		$seed = New-Entry '{ "resources.live.cores_open": true }'
		[ShotPlan]::ApplyUiState($ui, $seed)
		$out = $ui | ConvertTo-Json -Depth 10 | ConvertFrom-Json
		$out.ui_state."resources.live.cores_open" | Should Be $true
		$out.ui_state.other | Should Be 1
	}

	It "creates ui_state when ui.json has none" {
		$ui = New-Entry '{ "theme_id": "glass" }'
		$seed = New-Entry '{ "resources.live.cores_open": true }'
		[ShotPlan]::ApplyUiState($ui, $seed)
		$out = $ui | ConvertTo-Json -Depth 10 | ConvertFrom-Json
		$out.ui_state."resources.live.cores_open" | Should Be $true
	}

	It "leaves ui.json untouched without a seed" {
		$ui = New-Entry '{ "theme_id": "glass" }'
		[ShotPlan]::ApplyUiState($ui, $null)
		$ui.PSObject.Properties["ui_state"] | Should BeNullOrEmpty
	}
}
