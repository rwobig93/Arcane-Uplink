using module '.\perf\PerfCommon.psm1'

<#
.SYNOPSIS
	End-to-end check that the built Arcane Uplink UI still works and that
	`widget-*` windows cannot invoke main-window-only commands (item 8-5).

.DESCRIPTION
	`ui/src-tauri/build.rs` declares an ACL manifest for every app command
	(`ui/src-tauri/src/commands.rs`), so `capabilities/default.json` and
	`capabilities/widgets.json` decide which window label may invoke what.
	`ui/src-tauri/tests/command_acl.rs` proves that against the resolved ACL;
	this script proves it against a real running app, and - just as important -
	that the main window did not lose anything in the process.

	It starts the agent and the built UI, drives the app over the WebView2 CDP
	endpoint (the same technique scripts/perf/Measure-WidgetPerf.ps1 uses to
	reach `window.__TAURI_INTERNALS__.invoke`), and asserts:

	- main window: `pillar_request` returns live resources data, widget
	  management works, and no command is refused by the ACL;
	- widget window (opened through the app itself, then removed again):
	  `widget_get` and `widgets_feed_latest` work, while `pillar_request`,
	  `pillar_subscribe`, `pillar_unsubscribe`, `current_location`,
	  `set_close_to_tray_enabled`, `agent_set_log_level` and `widgets_add`
	  are refused.

	Needs a UI exe with an embedded frontend:
	`pnpm --dir ui tauri build --no-bundle` (or `cargo xtask build --release`).
	Every process it starts is stopped again, including on failure.

.PARAMETER UiExe
	uplink-ui executable to test. Defaults to target/release/uplink-ui.exe,
	falling back to target/debug/uplink-ui.exe.

.PARAMETER AgentExe
	uplink-agent executable to run in console mode. Defaults to
	target/dev-agent/uplink-agent.exe (see `cargo xtask agent`).

.PARAMETER DataDir
	Scratch agent data dir, removed afterwards. Defaults to
	target/perf/scratch-ui-acl.

.PARAMETER SkipAgent
	Test against whatever agent is (or is not) already running.

.PARAMETER TimeoutSeconds
	How long to wait for the UI's CDP endpoint and for each window to appear.

.EXAMPLE
	pnpm --dir ui tauri build --no-bundle
	pwsh -File scripts/Test-UiCommandAcl.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/Test-UiCommandAcl.ps1 (item 8-5)

	Windows only: it drives the app through WebView2's CDP endpoint, which
	WebKitGTK has no equivalent of. `cargo test -p uplink-ui --test
	command_acl` covers the same ACL on Linux, against the resolved ACL
	rather than a running app. An elevated shell cannot use the CDP endpoint
	at all (WebView2 ignores WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS when the
	host process is elevated), so run this from a normal shell.
#>

[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$AgentExe,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$DataDir,

	[Parameter(Mandatory = $false)]
	[switch]$SkipAgent,

	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 300)]
	[int]$TimeoutSeconds = 60
)

#region Classes

# Drives a running WebView2 host over the Chrome DevTools Protocol. WebView2
# opens the port because AppProcesses sets
# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS before launching the UI - a
# documented WebView2 automation technique, not a private API (the same one
# scripts/perf/Measure-WidgetPerf.ps1 uses).
class DevToolsClient {
	# Not Measure-WidgetPerf.ps1's port, so a perf run and this check can
	# never attach to each other's host process.
	static [int]$Port = 17846

	static [string] BrowserArguments() {
		return "--remote-debugging-port=$([DevToolsClient]::Port)"
	}

	# Page targets currently open, newest last. $null while the port is not
	# listening yet (WebView2 takes a moment after the host process starts).
	static [psobject[]] Pages() {
		try {
			$targets = Invoke-RestMethod -Uri "http://127.0.0.1:$([DevToolsClient]::Port)/json" -TimeoutSec 3 -ErrorAction Stop
			return @($targets | Where-Object { $_.type -eq "page" })
		}
		catch {
			return $null
		}
	}

	# The debugger URL of the one page whose URL matches $pattern, or $null.
	# The main window stays at `/`; widget windows navigate to `/widget/:id`
	# (ui/src/app/routes.tsx).
	static [string] FindPage([string]$pattern) {
		$pages = [DevToolsClient]::Pages()
		if (-not $pages) { return $null }
		$match = $pages | Where-Object { $_.url -like $pattern } | Select-Object -First 1
		if ($match) { return $match.webSocketDebuggerUrl }
		return $null
	}

	# The main window is the one page that is not a widget window.
	static [string] FindMainPage() {
		$pages = [DevToolsClient]::Pages()
		if (-not $pages) { return $null }
		$match = $pages | Where-Object { $_.url -notlike "*/widget/*" } | Select-Object -First 1
		if ($match) { return $match.webSocketDebuggerUrl }
		return $null
	}

	# Polls FindPage until it answers or $timeoutSeconds elapse.
	static [string] WaitForPage([string]$pattern, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			$url = [DevToolsClient]::FindPage($pattern)
			if ($url) { return $url }
			Start-Sleep -Milliseconds 500
		}
		return $null
	}

	# Runs $expression in the page behind $webSocketUrl (awaiting its
	# promise, returned by value) and returns the decoded CDP response, or
	# $null on any socket/timeout failure.
	static [psobject] Evaluate([string]$webSocketUrl, [string]$expression) {
		$socket = [System.Net.WebSockets.ClientWebSocket]::new()
		$cts = [System.Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(20))
		try {
			$socket.ConnectAsync([uri]$webSocketUrl, $cts.Token).GetAwaiter().GetResult()
			$request = @{
				id     = 1
				method = "Runtime.evaluate"
				params = @{ expression = $expression; awaitPromise = $true; returnByValue = $true }
			} | ConvertTo-Json -Depth 6 -Compress
			$sendBytes = [System.Text.Encoding]::UTF8.GetBytes($request)
			$socket.SendAsync([ArraySegment[byte]]::new($sendBytes), [System.Net.WebSockets.WebSocketMessageType]::Text, $true, $cts.Token).GetAwaiter().GetResult() | Out-Null

			$buffer = New-Object byte[] 65536
			$received = New-Object System.Text.StringBuilder
			do {
				$result = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $cts.Token).GetAwaiter().GetResult()
				$received.Append([System.Text.Encoding]::UTF8.GetString($buffer, 0, $result.Count)) | Out-Null
			} while (-not $result.EndOfMessage)

			return ($received.ToString() | ConvertFrom-Json)
		}
		catch {
			[Logger]::Logger.Log("CDP evaluate failed: $($PSItem.ToString())", "DarkGray")
			return $null
		}
		finally {
			$cts.Dispose()
			$socket.Dispose()
		}
	}

	# The visible text of a page, for checking the app actually rendered
	# rather than an error page. Empty string when the page cannot be read.
	static [string] PageText([string]$webSocketUrl) {
		$response = [DevToolsClient]::Evaluate($webSocketUrl, "document.body.innerText")
		if (-not $response -or -not $response.result -or $response.result.result.type -ne "string") { return "" }
		return [string]$response.result.result.value
	}

	# Polls PageText until the route's lazy chunks have mounted (the shell
	# shows "Loading..." until then), so what follows judges a loaded app.
	static [string] WaitForPageText([string]$webSocketUrl, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		$text = ""
		while ((Get-Date) -lt $deadline) {
			$text = [DevToolsClient]::PageText($webSocketUrl)
			if ($text.Length -gt 0 -and $text -notmatch "^\s*Loading\.\.\.\s*$") { return $text }
			Start-Sleep -Milliseconds 500
		}
		return $text
	}

	# The value InvokeCommand reports for a call that was accepted and is
	# still running when its deadline passes.
	static [string]$Pending = "<pending>"

	# Calls a Tauri command in that page's own context, exactly as the
	# frontend does (`@tauri-apps/api`'s invoke() is a thin wrapper over this
	# global). Returns @{ ok = $bool; value = <parsed>; error = <string> };
	# `ok = $false` with a $null error means the page could not be reached.
	static [hashtable] InvokeCommand([string]$webSocketUrl, [string]$command, [hashtable]$commandArgs) {
		return [DevToolsClient]::InvokeCommand($webSocketUrl, $command, $commandArgs, 0)
	}

	# As above, but stops waiting after $pendingMs and reports
	# `value = <pending>`. The ACL is checked before the command body runs and
	# refuses synchronously, so a call that is still pending was certainly not
	# refused - which is the only way to check a command that blocks on the OS
	# (`current_location` waits on the Windows Geolocator, which can outlast
	# any sensible deadline on a machine with no fix).
	static [hashtable] InvokeCommand([string]$webSocketUrl, [string]$command, [hashtable]$commandArgs, [int]$pendingMs) {
		$argsJson = ($commandArgs | ConvertTo-Json -Depth 6 -Compress)
		if (-not $commandArgs -or $commandArgs.Count -eq 0) { $argsJson = "{}" }
		$call = "window.__TAURI_INTERNALS__.invoke('$command', $argsJson)" + `
			".then(function (value) { return { ok: true, value: value === undefined ? null : value }; })" + `
			".catch(function (error) { return { ok: false, error: String(error && error.message ? error.message : error) }; })"
		if ($pendingMs -gt 0) {
			$call = "Promise.race([$call, new Promise(function (resolve) { setTimeout(function () " + `
				"{ resolve({ ok: true, value: '$([DevToolsClient]::Pending)' }); }, $pendingMs); })])"
		}
		$expression = "$call.then(function (result) { return JSON.stringify(result); })"

		$response = [DevToolsClient]::Evaluate($webSocketUrl, $expression)
		if (-not $response -or -not $response.result -or $response.result.exceptionDetails -or $response.result.result.type -ne "string") {
			return @{ ok = $false; value = $null; error = $null }
		}
		$decoded = $response.result.result.value | ConvertFrom-Json
		return @{ ok = [bool]$decoded.ok; value = $decoded.value; error = $decoded.error }
	}
}

# Starts and - whatever happens - stops the agent and UI this check drives.
class AppProcesses {
	[string]$UiExe
	[string]$AgentExe
	[string]$DataDir
	[System.Diagnostics.Process]$Ui
	[System.Diagnostics.Process]$Agent

	AppProcesses([string]$uiExe, [string]$agentExe, [string]$dataDir) {
		$this.UiExe = $uiExe
		$this.AgentExe = $agentExe
		$this.DataDir = $dataDir
	}

	[bool] StartAgent() {
		try {
			if (-not $this.AgentExe) { return $false }
			New-Item -ItemType Directory -Force -Path $this.DataDir | Out-Null
			$this.Agent = Start-Process -FilePath $this.AgentExe `
				-ArgumentList @("console", "--data-dir", $this.DataDir) `
				-PassThru -WindowStyle Hidden
			[Logger]::Logger.Log("agent started (pid $($this.Agent.Id), data dir $($this.DataDir))", "DarkGray")
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	[bool] StartUi() {
		try {
			$previous = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
			$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = [DevToolsClient]::BrowserArguments()
			try {
				$this.Ui = Start-Process -FilePath $this.UiExe -PassThru
			}
			finally {
				$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previous
			}
			[Logger]::Logger.Log("ui started (pid $($this.Ui.Id), CDP port $([DevToolsClient]::Port))", "DarkGray")
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	# Stops everything this instance started (WebView2 children exit with
	# their host) and clears the scratch data dir.
	[void] Stop() {
		foreach ($process in @($this.Ui, $this.Agent)) {
			if ($process -and -not $process.HasExited) {
				try { Stop-Process -Id $process.Id -Force -ErrorAction Stop }
				catch { [Logger]::Logger.Log("could not stop pid $($process.Id): $($PSItem.ToString())", "DarkGray") }
			}
		}
		Start-Sleep -Milliseconds 500
		if ($this.DataDir -and (Test-Path $this.DataDir)) {
			Remove-Item -Recurse -Force -LiteralPath $this.DataDir -ErrorAction SilentlyContinue
		}
	}
}

# Collects pass/fail results so one run reports every problem, not just the
# first - a half-broken ACL is much easier to read that way.
class CheckResults {
	[int]$Passed = 0
	[System.Collections.Generic.List[string]]$Failures = [System.Collections.Generic.List[string]]::new()

	[void] Assert([bool]$condition, [string]$description) {
		if ($condition) {
			$this.Passed++
			[Logger]::Logger.Log("  ok   $description", "Green")
		}
		else {
			$this.Failures.Add($description)
			[Logger]::Logger.Log("  FAIL $description", "Red")
		}
	}

	# A command the window may call: it must resolve, or at least fail for a
	# reason that is not the ACL (a real geolocation error still proves the
	# call reached the command).
	[void] AssertAllowed([hashtable]$result, [string]$description) {
		$refused = $result.error -and $result.error -match "not allowed"
		$unreachable = -not $result.ok -and -not $result.error
		$detail = if ($result.error) { "error: $($result.error)" } elseif ($result.value -is [string]) { "value: $($result.value)" } else { "resolved" }
		$this.Assert(-not $refused -and -not $unreachable, "$description ($detail)")
	}

	[void] AssertRefused([hashtable]$result, [string]$description) {
		$refused = -not $result.ok -and $result.error -and $result.error -match "not allowed"
		$this.Assert($refused, "$description (error: $($result.error))")
	}
}

#endregion Classes

#region Script Execution

$startTime = Get-Date
$repoRoot = Split-Path -Parent $PSScriptRoot
$processes = $null

try {
	if (-not $UiExe) {
		foreach ($candidate in @("target\release\uplink-ui.exe", "target\debug\uplink-ui.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $UiExe = $full; break }
		}
	}
	if (-not $UiExe -or -not (Test-Path $UiExe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found - build it first: pnpm --dir ui tauri build --no-bundle")
	}
	if (-not $SkipAgent -and -not $AgentExe) {
		foreach ($candidate in @("target\dev-agent\uplink-agent.exe", "target\debug\uplink-agent.exe", "target\release\uplink-agent.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $AgentExe = $full; break }
		}
	}
	if (-not $DataDir) { $DataDir = Join-Path $repoRoot "target\perf\scratch-ui-acl" }
	if ($SkipAgent) { $AgentExe = $null }

	[Logger]::Logger.Log("UI: $UiExe", "Cyan")
	[Logger]::Logger.Log("agent: $(if ($AgentExe) { $AgentExe } else { '<none>' })", "Cyan")

	$processes = [AppProcesses]::new($UiExe, $AgentExe, $DataDir)
	$results = [CheckResults]::new()

	if ($AgentExe -and -not $processes.StartAgent()) {
		[ScriptControl]::StopOnFailure("could not start the agent")
	}
	if (-not $processes.StartUi()) {
		[ScriptControl]::StopOnFailure("could not start the UI")
	}

	$deadline = (Get-Date).AddSeconds($TimeoutSeconds)
	$mainPage = $null
	while (-not $mainPage -and (Get-Date) -lt $deadline) {
		$mainPage = [DevToolsClient]::FindMainPage()
		if (-not $mainPage) { Start-Sleep -Milliseconds 500 }
	}
	if (-not $mainPage) {
		[ScriptControl]::StopOnFailure("the UI's CDP endpoint never came up on port $([DevToolsClient]::Port) within ${TimeoutSeconds}s - an elevated shell cannot use it (WebView2 ignores the env var when elevated)")
	}

	[Logger]::Logger.LogDisplay("Main window", "Cyan")

	$mainText = [DevToolsClient]::WaitForPageText($mainPage, $TimeoutSeconds)
	$results.Assert($mainText.Length -gt 0 -and $mainText -notmatch "not allowed", "the app shell rendered without a permission error (first line: $(($mainText -split "`n" | Select-Object -First 1)))")

	$platform = [DevToolsClient]::InvokeCommand($mainPage, "current_platform", @{})
	$results.Assert($platform.ok -and $platform.value -eq "windows", "current_platform returns 'windows' (value: $($platform.value))")

	$snapshot = [DevToolsClient]::InvokeCommand($mainPage, "pillar_request", @{ pillar = "resources"; command = @{ Read = "Snapshot" } })
	$results.Assert($snapshot.ok -and $snapshot.value.status -eq "ok", "pillar_request resources Snapshot loads data (status: $($snapshot.value.status), source: $($snapshot.value.source), error: $($snapshot.error))")

	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "ipc_connection_status", @{}), "ipc_connection_status is allowed")
	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "agent_status", @{}), "agent_status is allowed")
	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "tray_status", @{}), "tray_status is allowed")
	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "widgets_list", @{}), "widgets_list is allowed")
	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "pillar_mode", @{}), "pillar_mode is allowed")
	# Not asserted successful: a machine with location services off answers
	# with a typed geolocation error and one without a fix keeps the call
	# pending - both prove the command was reached rather than refused.
	$results.AssertAllowed([DevToolsClient]::InvokeCommand($mainPage, "current_location", @{}, 4000), "current_location is allowed")

	[Logger]::Logger.LogDisplay("Widget window", "Cyan")

	$widget = [DevToolsClient]::InvokeCommand($mainPage, "widgets_add", @{ kind = "compact-horizontal"; mode = "window"; width = 320.0; height = 160.0 })
	if (-not $widget.ok) {
		[ScriptControl]::StopOnFailure("the main window could not add a widget ($($widget.error)) - with no widget window there is nothing to check")
	}
	$widgetId = $widget.value.id
	$results.Assert($true, "main window added widget '$widgetId'")

	try {
		$opened = [DevToolsClient]::InvokeCommand($mainPage, "widgets_set_open", @{ id = $widgetId; open = $true })
		$results.Assert($opened.ok, "main window opened the widget window (error: $($opened.error))")

		$widgetPage = [DevToolsClient]::WaitForPage("*/widget/$widgetId*", $TimeoutSeconds)
		if (-not $widgetPage) {
			[ScriptControl]::StopOnFailure("the widget window never appeared as a CDP target within ${TimeoutSeconds}s")
		}

		$widgetText = [DevToolsClient]::WaitForPageText($widgetPage, $TimeoutSeconds)
		$results.Assert($widgetText.Length -gt 0 -and $widgetText -notmatch "not allowed", "the widget rendered without a permission error (text: $($widgetText -replace "`n", ' '))")

		$results.AssertAllowed([DevToolsClient]::InvokeCommand($widgetPage, "widget_get", @{ id = $widgetId }), "widget may read its own config")
		$results.AssertAllowed([DevToolsClient]::InvokeCommand($widgetPage, "widgets_feed_latest", @{}), "widget may read the shared feed")

		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "current_location", @{}), "widget is refused current_location")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "set_close_to_tray_enabled", @{ enabled = $true }), "widget is refused set_close_to_tray_enabled")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "agent_set_log_level", @{ level = "debug" }), "widget is refused agent_set_log_level")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "widgets_add", @{ kind = "full"; mode = "window"; width = 320.0; height = 160.0 }), "widget is refused widgets_add")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "widgets_list", @{}), "widget is refused widgets_list")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "pillar_unsubscribe", @{ id = 1 }), "widget is refused pillar_unsubscribe")
		# A widget never talks to the agent: its data comes from the host-owned
		# `widgets://feed` broadcast, whose history seed the host fetches for it
		# (item 8-7), so the pillar commands are not in its capability at all.
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "pillar_request", @{ pillar = "resources"; command = @{ Read = "Snapshot" } }), "widget is refused pillar_request")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "pillar_subscribe", @{ pillar = "resources"; topic = @{ Snapshot = @{ interval_ms = 1000; include_processes = $false } } }), "widget is refused pillar_subscribe")
		$results.AssertRefused([DevToolsClient]::InvokeCommand($widgetPage, "current_platform", @{}), "widget is refused current_platform")
	}
	finally {
		$removed = [DevToolsClient]::InvokeCommand($mainPage, "widgets_remove", @{ id = $widgetId })
		[Logger]::Logger.Log("removed widget '$widgetId' (ok: $($removed.ok) $($removed.error))", "DarkGray")
	}

	[Logger]::Logger.LogDisplay("$($results.Passed) checks passed, $($results.Failures.Count) failed", $(if ($results.Failures.Count -eq 0) { "Green" } else { "Red" }))
	if ($results.Failures.Count -gt 0) {
		foreach ($failure in $results.Failures) { [Logger]::Logger.Log("  $failure", "Red") }
		[ScriptControl]::StopOnFailure("the running app does not match the intended command ACL")
	}
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}
finally {
	if ($processes) { $processes.Stop() }
}

[ScriptControl]::StopExecution($startTime)

#endregion Script Execution
