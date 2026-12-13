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

Describe "ShotPlan.GroupKey extras" {
	It "ignores mask" {
		$plain = New-Entry '{ "name": "a" }'
		$masked = New-Entry '{ "name": "b", "mask": [[1, 2, 3, 4]] }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Be ([ShotPlan]::GroupKey($masked, "glass"))
	}

	It "separates entries with different uiConfig" {
		$plain = New-Entry '{ "name": "a" }'
		$zoned = New-Entry '{ "name": "b", "uiConfig": { "time_zone": "Europe/Berlin" } }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($zoned, "glass"))
	}

	It "ignores a route/tab deep link" {
		$a = New-Entry '{ "name": "a", "route": "settings/os" }'
		$b = New-Entry '{ "name": "b", "route": "settings/data" }'
		[ShotPlan]::GroupKey($a, "glass") | Should Be ([ShotPlan]::GroupKey($b, "glass"))
	}
}

Describe "ShotPlan.MaskRects" {
	It "is empty without a mask" {
		@([ShotPlan]::MaskRects((New-Entry '{ "name": "a" }'))).Count | Should Be 0
	}

	It "flattens rects into quadruples" {
		$entry = New-Entry '{ "name": "a", "mask": [[1, 2, 3, 4], [10, 20, 30, 40]] }'
		([ShotPlan]::MaskRects($entry) -join ",") | Should Be "1,2,3,4,10,20,30,40"
	}

	It "rejects a rect with a wrong length or size" {
		{ [ShotPlan]::MaskRects((New-Entry '{ "name": "a", "mask": [[1, 2, 3]] }')) } | Should Throw
		{ [ShotPlan]::MaskRects((New-Entry '{ "name": "a", "mask": [[1, 2, 0, 4]] }')) } | Should Throw
	}
}

Describe "ShotPlan.ApplyUiConfig" {
	It "sets top-level ui.json fields" {
		$ui = New-Entry '{ "theme_id": "glass", "time_zone": null }'
		[ShotPlan]::ApplyUiConfig($ui, (New-Entry '{ "time_zone": "Europe/Berlin", "time_format": "h12" }'))
		$ui.time_zone | Should Be "Europe/Berlin"
		$ui.time_format | Should Be "h12"
		$ui.theme_id | Should Be "glass"
	}
}

Describe "ShotPlan.Lint" {
	It "passes a route/tab entry through unchanged" {
		$entry = New-Entry '{ "name": "a", "route": "settings/appearance" }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 0
		$entry.route | Should Be "settings/appearance"
	}

	It "flags duplicate names, unknown routes and malformed tabs" {
		$entries = @(
			(New-Entry '{ "name": "a", "route": "overview" }'),
			(New-Entry '{ "name": "a", "route": "nowhere" }'),
			(New-Entry '{ "name": "b", "route": "settings/Bad Tab" }')
		)
		@([ShotPlan]::Lint($entries)).Count | Should Be 3
	}

	It "flags a tab bar click without a tab deep link" {
		$entry = New-Entry '{ "name": "a", "route": "settings", "clicks": [ { "x": 316, "y": 121 } ] }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 1
	}

	It "allows clicks outside the tab bar band and widget clicks" {
		$entry = New-Entry '{ "name": "a", "route": "overview", "clicks": [ { "x": 1, "y": 20 }, { "x": 1, "y": 300 }, { "target": "widget", "x": 1, "y": 121 } ] }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 0
	}

	It "flags a malformed mask" {
		$entry = New-Entry '{ "name": "a", "mask": [[1, 2]] }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 1
	}

	It "accepts the shipped plan" {
		$plan = Join-Path (Split-Path -Parent $PSScriptRoot) "doc-screenshots.json"
		$entries = @((Get-Content $plan -Raw | ConvertFrom-Json) | ForEach-Object { $_ })
		$problems = @([ShotPlan]::Lint($entries))
		($problems -join "; ") | Should BeNullOrEmpty
	}
}

Describe "ShotPlan.Coverage" {
	It "passes when entries and references match" {
		$entries = @((New-Entry '{ "name": "a" }'), (New-Entry '{ "name": "b", "pending": true }'))
		@([ShotPlan]::Coverage($entries, @("a"))).Count | Should Be 0
	}

	It "flags an unreferenced entry, a missing entry, a stale pending flag and a bare skip" {
		$entries = @((New-Entry '{ "name": "a" }'), (New-Entry '{ "name": "b", "pending": true }'), (New-Entry '{ "name": "c", "skip": true }'))
		@([ShotPlan]::Coverage($entries, @("b", "z"))).Count | Should Be 5
	}

	It "matches the shipped plan against the images the docs reference" {
		$docs = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $PSScriptRoot))
		$files = @((Join-Path $docs "README.md")) + @(Get-ChildItem (Join-Path $docs "docs\user") -Filter *.md | ForEach-Object { $_.FullName })
		$refs = @($files | ForEach-Object { Select-String -Path $_ -Pattern "images/([A-Za-z0-9_-]+)\.png" -AllMatches } | ForEach-Object { $_.Matches } | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
		$plan = Join-Path (Split-Path -Parent $PSScriptRoot) "doc-screenshots.json"
		$entries = @((Get-Content $plan -Raw | ConvertFrom-Json) | ForEach-Object { $_ })
		(([ShotPlan]::Coverage($entries, $refs)) -join "; ") | Should BeNullOrEmpty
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
