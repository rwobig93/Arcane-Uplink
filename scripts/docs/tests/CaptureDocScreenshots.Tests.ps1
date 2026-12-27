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

$backupMatch = [regex]::Match($content, "(?s)class Logger \{.*?\r?\n\}\r?\n\s*class ConfigBackup \{.*?\r?\n\}\r?\n")
if (-not $backupMatch.Success) {
	throw "no 'class ConfigBackup' block found in $scriptPath"
}
Invoke-Expression $backupMatch.Value

function New-Entry([string]$json) {
	return $json | ConvertFrom-Json
}

Describe "ConfigBackup on a first run" {
	It "seeds ui.json into a missing folder and removes it again" {
		$dir = Join-Path $TestDrive "no-settings-yet"
		$backup = [ConfigBackup]::new($dir)
		$backup.Save()
		$ui = $backup.UiSettings()
		$ui.version | Should Be 1
		[ShotPlan]::ApplyUiConfig($ui, (New-Entry '{ "theme_id": "glass", "title_bar": "themed" }'))
		$backup.WriteUi($ui)
		$path = Join-Path $dir "ui.json"
		([System.IO.File]::ReadAllBytes($path))[0] | Should Be ([byte][char]"{")
		(Get-Content $path -Raw | ConvertFrom-Json).theme_id | Should Be "glass"
		$backup.Restore()
		Test-Path $path | Should Be $false
	}

	It "reads an existing ui.json that starts with a byte-order mark" {
		$dir = Join-Path $TestDrive "existing"
		New-Item -ItemType Directory -Force -Path $dir | Out-Null
		[System.IO.File]::WriteAllText((Join-Path $dir "ui.json"), '{"version":1,"theme_id":"tron"}', (New-Object System.Text.UTF8Encoding($true)))
		$backup = [ConfigBackup]::new($dir)
		$backup.Save()
		$backup.UiSettings().theme_id | Should Be "tron"
	}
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

Describe "ShotPlan route selectors" {
	It "accepts route/tab?key=value pairs with encoded spaces" {
		$entry = New-Entry '{ "name": "a", "route": "reachability/path?target=Branch%20office%20VPN&hop=3" }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 0
	}

	It "accepts a selector on a route without a tab and an empty value" {
		$fix = New-Entry '{ "name": "a", "route": "overview?fix=open" }'
		$clear = New-Entry '{ "name": "b", "route": "events/log?search=" }'
		@([ShotPlan]::Lint(@($fix, $clear))).Count | Should Be 0
	}

	It "flags a raw space or a pair without a key=value shape" {
		$space = New-Entry '{ "name": "a", "route": "alerts/rules?edit=CPU stays high" }'
		$bare = New-Entry '{ "name": "b", "route": "alerts/rules?edit" }'
		@([ShotPlan]::Lint(@($space, $bare))).Count | Should Be 2
	}

	It "still rejects an unknown route that carries a selector" {
		$entry = New-Entry '{ "name": "a", "route": "nowhere/tab?key=value" }'
		@([ShotPlan]::Lint(@($entry))).Count | Should Be 1
	}
}

Describe "ShotPlan env, holder and widgets" {
	It "separates entries with different env" {
		$plain = New-Entry '{ "name": "a" }'
		$variant = New-Entry '{ "name": "b", "env": { "ARCANE_UPLINK_DEMO_VARIANT": "no-cpu-sensor" } }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($variant, "glass"))
	}

	It "gives entries with the same env the same key" {
		$a = New-Entry '{ "name": "a", "env": { "K": "v" } }'
		$b = New-Entry '{ "name": "b", "env": { "K": "v" } }'
		[ShotPlan]::GroupKey($a, "glass") | Should Be ([ShotPlan]::GroupKey($b, "glass"))
	}

	It "separates a holder entry and a widget entry from plain ones" {
		$plain = New-Entry '{ "name": "a" }'
		$holder = New-Entry '{ "name": "b", "env": { "ARCANE_UPLINK_STORAGE_ROOT": "{storageRoot}" }, "holder": true }'
		$widget = New-Entry '{ "name": "c", "target": "widget" }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($holder, "glass"))
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($widget, "glass"))
	}

	It "reads the demo variant and the storage token from env" {
		$entry = New-Entry '{ "name": "a", "env": { "ARCANE_UPLINK_DEMO_VARIANT": "no-cpu-sensor", "ARCANE_UPLINK_STORAGE_ROOT": "{storageRoot}" } }'
		[ShotPlan]::Variant($entry) | Should Be "no-cpu-sensor"
		[ShotPlan]::UsesStorage($entry) | Should Be $true
		[ShotPlan]::Variant((New-Entry '{ "name": "b" }')) | Should Be ""
		[ShotPlan]::UsesStorage((New-Entry '{ "name": "b", "env": { "K": "v" } }')) | Should Be $false
	}

	It "flags a bad env name and a holder without the storage token" {
		$badName = New-Entry '{ "name": "a", "env": { "lower": "v" } }'
		$noStorage = New-Entry '{ "name": "b", "holder": true }'
		@([ShotPlan]::Lint(@($badName, $noStorage))).Count | Should Be 2
	}

	It "detects widget windows in the target and in input steps" {
		[ShotPlan]::NeedsWidgets((New-Entry '{ "name": "a", "target": "widget" }')) | Should Be $true
		[ShotPlan]::NeedsWidgets((New-Entry '{ "name": "b", "target": "popup", "clicks": [ { "target": "widget", "x": 1, "y": 2 } ] }')) | Should Be $true
		[ShotPlan]::NeedsWidgets((New-Entry '{ "name": "c", "clicks": [ { "x": 1, "y": 2 } ] }')) | Should Be $false
	}

	It "ships widget seeds with one open widget each" {
		$docsDir = Split-Path -Parent $PSScriptRoot
		$entries = @((Get-Content (Join-Path $docsDir "doc-screenshots.json") -Raw | ConvertFrom-Json) | ForEach-Object { $_ })
		$fallback = Join-Path $docsDir "widgets-demo.json"
		$paths = @($entries | Where-Object { -not $_.skip -and [ShotPlan]::NeedsWidgets($_) } | ForEach-Object { [ShotPlan]::WidgetsSeed($_, $docsDir, $fallback) } | Sort-Object -Unique)
		$paths.Count | Should Be 2
		foreach ($path in $paths) {
			$seed = Get-Content $path -Raw | ConvertFrom-Json
			@($seed.widgets).Count | Should Be 1
			$seed.widgets[0].open | Should Be $true
		}
	}
}

Describe "ShotPlan widgets file" {
	It "separates entries with different widgets files" {
		$plain = New-Entry '{ "name": "a", "target": "widget" }'
		$named = New-Entry '{ "name": "b", "target": "widget", "widgets": "one.json" }'
		$other = New-Entry '{ "name": "c", "target": "widget", "widgets": "two.json" }'
		[ShotPlan]::GroupKey($plain, "glass") | Should Not Be ([ShotPlan]::GroupKey($named, "glass"))
		[ShotPlan]::GroupKey($named, "glass") | Should Not Be ([ShotPlan]::GroupKey($other, "glass"))
	}

	It "resolves the named file, the fallback or nothing" {
		$docsDir = Split-Path -Parent $PSScriptRoot
		$named = New-Entry '{ "name": "a", "widgets": "widgets-page.json" }'
		[ShotPlan]::WidgetsSeed($named, $docsDir, "fallback.json") | Should Be (Join-Path $docsDir "widgets-page.json")
		[ShotPlan]::WidgetsSeed((New-Entry '{ "name": "b", "target": "widget" }'), $docsDir, "fallback.json") | Should Be "fallback.json"
		[ShotPlan]::WidgetsSeed((New-Entry '{ "name": "c" }'), $docsDir, "fallback.json") | Should Be ""
	}

	It "throws for a missing file" {
		$entry = New-Entry '{ "name": "a", "widgets": "no-such-widgets.json" }'
		{ [ShotPlan]::WidgetsSeed($entry, (Split-Path -Parent $PSScriptRoot), "fallback.json") } | Should Throw "widgets file not found"
	}

	It "seeds the Widgets page with one closed full strip" {
		$docsDir = Split-Path -Parent $PSScriptRoot
		$seed = Get-Content (Join-Path $docsDir "widgets-page.json") -Raw | ConvertFrom-Json
		@($seed.widgets).Count | Should Be 1
		$seed.widgets[0].kind | Should Be "full"
		$seed.widgets[0].open | Should Be $false
	}
}
