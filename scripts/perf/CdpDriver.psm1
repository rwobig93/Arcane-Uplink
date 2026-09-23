<#
.SYNOPSIS
	Chrome DevTools Protocol (CDP) driver for a running Arcane Uplink UI's
	WebView2 host - the committed, reusable half of what had previously been
	rebuilt from scratch three times in a scratchpad location during phase 9
	(see .claude/memories/repo/driving-the-app.md, item 10-4).

.DESCRIPTION
	Extracted from scripts/perf/Measure-WidgetPerf.ps1's `[WebViewDevTools]`
	class so any script under scripts/perf/ - not just the widget harness -
	can attach to a running app's CDP port (or launch one with it open) and
	evaluate JavaScript in the main window's page context over
	`Runtime.evaluate`, without duplicating the WebSocket/CDP plumbing.
	`Measure-WidgetPerf.ps1` (close-to-tray) now consumes this module; see
	that script's own doc comment for the widget-perf-specific pieces (the
	`set_close_to_tray_enabled` Tauri command call) that stayed there instead
	of moving here, since they are app-specific, not generic CDP driving.

	`Measure-EffectsFramePacing.ps1` (its own private `[CdpEvaluator]`) and
	scripts/Test-UiCommandAcl.ps1 (its own private `[DevToolsClient]`) were
	out of scope for item 10-4 and carried private CDP drivers of their own
	until item 13-5 moved both onto this module - `EvaluateOnMainWindowOnce`,
	`InvokeCommand`, `PageText`/`WaitForPageText`, `FindPage`/`WaitForTarget`
	below exist for their sake. Both scripts keep their own CDP port as a
	script-local value (17845/17846) - this module never bakes in a port.

	A `.psm1`, not a dot-sourced `.ps1`, for the same reason as
	PerfCommon.psm1 - see that file's own doc comment: PowerShell classes
	resolve the types their method bodies reference ahead of time, which
	`using module` (not dot-sourcing) satisfies:

		using module '.\CdpDriver.psm1'

	Deliberately has no dependency on PerfCommon.psm1's own types (`Logger`
	etc.) - this module is self-contained, so a caller only needs the one
	`using module` line above; failures are surfaced by throwing (see
	`ParseEvaluateResponse`/`EvaluateOnMainWindow`) or, for the low-level
	transport-only `Evaluate`, via `Write-Verbose`, rather than a
	`[Logger]::Logger.Log(...)` call from a module a caller may not have
	`PerfCommon.psm1` loaded to use.

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/CdpDriver.psm1 (item 10-4, extracted from
	Measure-WidgetPerf.ps1's [WebViewDevTools] class)
#>

# Everything the WebView2 CDP driver needs: find the main window's page
# target from the /json target list, evaluate an expression in it over
# Runtime.evaluate (with request/response id correlation, since a CDP socket
# can interleave asynchronous event notifications with this call's own
# reply), and decode the result or throw loudly on any CDP-level failure.
# Static methods only (no live state to carry between calls), the same shape
# as [MachineState]/[ProcessBreakdown] in PerfCommon.psm1 - a caller never
# needs to construct one.
class WebViewDevTools {
	# Arbitrary fixed port used by scripts/perf/Measure-WidgetPerf.ps1: only
	# one uplink-ui host process runs at a time there, so nothing else
	# contends for it. A caller driving its own app is free to pick any other
	# port instead - every method below takes it as a parameter rather than
	# assuming this default.
	static [int]$DefaultPort = 17845

	# Monotonically increasing CDP request id, shared across every call in
	# this process - see BuildEvaluateRequest/MessageMatchesRequestId for why
	# each call needs its own id rather than reusing a fixed one.
	static [int]$NextRequestId = 1

	# The value InvokeCommand reports for a call that was accepted and is
	# still running when its own deadline passes (see InvokeCommand's
	# 4-argument overload) - moved here from Test-UiCommandAcl.ps1's private
	# [DevToolsClient] (item 13-5) so any caller of InvokeCommand shares one
	# sentinel rather than each caller inventing its own.
	static [string]$Pending = "<pending>"

	# True when the current process is elevated (High Integrity Level,
	# Administrator). The Chromium/WebView2 Runtime (observed from Runtime
	# 150 onward) deliberately ignores user-scoped CDP overrides - including
	# the WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS environment variable
	# LaunchWithCdp/BrowserArguments set - for an elevated host process, as a
	# hardening measure (MicrosoftEdge/WebView2Feedback#5640, #5718): only an
	# HKLM policy or the WebView2 API itself are honored elevated. Callers
	# must check this (LaunchWithCdp and EvaluateOnMainWindow both do, and
	# throw with this explanation) rather than discover it only after a
	# "could not reach the app over CDP" timeout, which looks identical to a
	# slow race but never resolves no matter how long it waits.
	static [bool] IsElevated() {
		$principal = New-Object System.Security.Principal.WindowsPrincipal([System.Security.Principal.WindowsIdentity]::GetCurrent())
		return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	# Value for WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS that opens the CDP port
	# - a documented WebView2/CDP automation technique (used by Playwright's
	# WebView2 support and the `tauri-cdp` template), not a private API.
	static [string] BrowserArguments([int]$port) {
		return "--remote-debugging-port=$port"
	}

	# Launches $exePath with the CDP port open, returning the launched
	# Process (`-PassThru`) so the caller owns its lifetime - the "launch"
	# half of attach-or-launch. Throws immediately, before touching
	# $exePath, when this shell is elevated (see IsElevated's own doc
	# comment) rather than launching a process whose CDP port will silently
	# never open.
	static [System.Diagnostics.Process] LaunchWithCdp([string]$exePath, [int]$port) {
		if ([WebViewDevTools]::IsElevated()) {
			throw "WebViewDevTools.LaunchWithCdp: this shell is elevated (Administrator) - WebView2 (Runtime 150+) deliberately ignores WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS for an elevated host process (MicrosoftEdge/WebView2Feedback#5640, #5718), so the CDP port would never open no matter how long a caller waits. Re-run from a non-elevated shell."
		}
		$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = [WebViewDevTools]::BrowserArguments($port)
		return Start-Process -FilePath $exePath -PassThru
	}

	# Picks the main-window CDP target out of a raw `/json` target list - not
	# a widget window (`ui/src/app/routes.tsx`: widget windows navigate to
	# `/widget/:id`, the main window stays at `/`), and a "page" target, not
	# e.g. a background/service-worker target WebView2 can also list. $null
	# for a $null/empty list or one with no matching target. Pure - unit
	# tested against a synthetic list in
	# scripts/perf/tests/CdpDriver.Tests.ps1, no live CDP endpoint needed.
	static [psobject] SelectMainWindowTarget([array]$targets) {
		if (-not $targets) { return $null }
		return $targets | Where-Object { $_.type -eq "page" -and $_.url -notlike "*/widget/*" } | Select-Object -First 1
	}

	# Fetches `http://127.0.0.1:$port/json` once and returns every target on
	# it (page, background/service-worker, etc.), or $null if the port isn't
	# listening yet or the request otherwise fails - the single place every
	# other target-lookup method below goes through, so a transport failure
	# only needs handling once. Item 13-5: extracted out of
	# FindMainWindowWebSocketUrl so [DevToolsClient]'s former `Pages()` and
	# `WaitForPage()` (scripts/Test-UiCommandAcl.ps1) have a shared source of
	# raw targets to filter/match against instead of each re-implementing
	# this same `Invoke-RestMethod` call.
	static [psobject[]] ListTargets([int]$port) {
		try {
			$targets = Invoke-RestMethod -Uri "http://127.0.0.1:$port/json" -TimeoutSec 3 -ErrorAction Stop
			return @($targets)
		}
		catch {
			return $null
		}
	}

	# Polls `http://127.0.0.1:$port/json` once and returns the main window's
	# `webSocketDebuggerUrl`, or $null if the port isn't listening yet or no
	# matching target exists yet (WebView2 subprocess/document creation both
	# take a moment after the host process starts) - callers that need to
	# wait poll this in a loop (see EvaluateOnMainWindow).
	static [string] FindMainWindowWebSocketUrl([int]$port) {
		$targets = [WebViewDevTools]::ListTargets($port)
		if (-not $targets) { return $null }
		$main = [WebViewDevTools]::SelectMainWindowTarget($targets)
		if ($main) { return $main.webSocketDebuggerUrl }
		return $null
	}

	# Narrows a raw `/json` target list down to "page" targets only (not a
	# background/service-worker target WebView2 can also list) - the same
	# first filtering step [DevToolsClient]::Pages() used to do on its own,
	# item 13-5. A $null or empty $targets returns an empty array, never
	# $null, so a caller can always enumerate the result.
	static [psobject[]] FilterPageTargets([array]$targets) {
		if (-not $targets) { return @() }
		return @($targets | Where-Object { $_.type -eq "page" })
	}

	# The first target in $targets whose url matches the wildcard $pattern
	# (`-like` semantics, e.g. "*/widget/$id*"), or $null. Pure - unit tested
	# against a synthetic list in scripts/perf/tests/CdpDriver.Tests.ps1, no
	# live CDP endpoint needed. Item 13-5: generalises
	# [DevToolsClient]::FindPage($pattern) (scripts/Test-UiCommandAcl.ps1),
	# which matched against its own private `Pages()` call - here the caller
	# passes whichever target list it already has (typically the result of
	# FilterPageTargets), keeping this method itself free of any HTTP call.
	static [psobject] FindPage([array]$targets, [string]$pattern) {
		if (-not $targets) { return $null }
		return $targets | Where-Object { $_.url -like $pattern } | Select-Object -First 1
	}

	# Polls port $port until a page target matching $pattern appears, or
	# $timeoutSeconds elapses. Item 13-5: generalises
	# [DevToolsClient]::WaitForPage (scripts/Test-UiCommandAcl.ps1), which
	# waited for e.g. a newly opened widget window's `*/widget/$id*` page to
	# appear as a CDP target.
	static [string] WaitForTarget([int]$port, [string]$pattern, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			$pages = [WebViewDevTools]::FilterPageTargets([WebViewDevTools]::ListTargets($port))
			$match = [WebViewDevTools]::FindPage($pages, $pattern)
			if ($match) { return [string]$match.webSocketDebuggerUrl }
			Start-Sleep -Milliseconds 500
		}
		return $null
	}

	# The JSON-RPC-shaped CDP request body for one Runtime.evaluate call.
	# Pure - unit tested in scripts/perf/tests/CdpDriver.Tests.ps1.
	static [hashtable] BuildEvaluateRequest([int]$id, [string]$expression) {
		return @{
			id     = $id
			method = "Runtime.evaluate"
			params = @{ expression = $expression; awaitPromise = $true; returnByValue = $true }
		}
	}

	# True only when $message carries an "id" field equal to $requestId -
	# i.e. it is the reply to *this* call's own Runtime.evaluate, not an
	# unrelated asynchronous CDP event notification (which has a
	# "method"/"params" shape and no "id") arriving on the same socket
	# in between. Pure function of an already-decoded message object, so it
	# is unit-testable without a live socket - see
	# scripts/perf/tests/CdpDriver.Tests.ps1.
	static [bool] MessageMatchesRequestId([psobject]$message, [int]$requestId) {
		if (-not $message) { return $false }
		$idProperty = $message.PSObject.Properties["id"]
		if (-not $idProperty -or $null -eq $idProperty.Value) { return $false }
		return [int]$idProperty.Value -eq $requestId
	}

	# Low-level one-shot Runtime.evaluate over $webSocketUrl: connects, sends
	# a request with a freshly allocated id, and keeps receiving whole
	# messages (skipping any that don't match that id - see
	# MessageMatchesRequestId) until this call's own reply arrives or the 10s
	# deadline is reached. Returns the raw decoded response object - callers
	# that want "throw loudly on a CDP/JS failure" should pass it through
	# ParseEvaluateResponse rather than inspecting it by hand (this method
	# itself never throws for a CDP-level or JS-level failure, only for a
	# transport failure, and even then returns $null rather than throwing, to
	# preserve existing callers that already branch on a $null return - see
	# Measure-WidgetPerf.ps1's close-to-tray command, which still calls this
	# directly for that reason).
	static [psobject] Evaluate([string]$webSocketUrl, [string]$expression) {
		return [WebViewDevTools]::Evaluate($webSocketUrl, $expression, 10, 16384)
	}

	# As above, with a caller-chosen deadline instead of the fixed 10s -
	# item 13-5: Measure-EffectsFramePacing.ps1's probe install/sample/dump
	# calls need 20s/30s/120s respectively (its own private [CdpEvaluator]
	# already took a per-call timeout; this overload is that same knob on
	# the shared driver, with the 16384B receive buffer unchanged).
	static [psobject] Evaluate([string]$webSocketUrl, [string]$expression, [int]$timeoutSeconds) {
		return [WebViewDevTools]::Evaluate($webSocketUrl, $expression, $timeoutSeconds, 16384)
	}

	# As above, with a caller-chosen receive buffer size too. The buffer only
	# controls how many ReceiveAsync round trips a large message takes to
	# arrive - the loop below keeps reading until `EndOfMessage`, so message
	# size was never capped by the fixed 16384B buffer; a caller expecting a
	# large payload (e.g. Measure-EffectsFramePacing.ps1's frame-pacing dump,
	# whose former private [CdpEvaluator] used 262144B) can still pass a
	# larger one to cut down on receive-loop iterations.
	static [psobject] Evaluate([string]$webSocketUrl, [string]$expression, [int]$timeoutSeconds, [int]$bufferSize) {
		$socket = [System.Net.WebSockets.ClientWebSocket]::new()
		$cts = [System.Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($timeoutSeconds))
		try {
			$socket.ConnectAsync([uri]$webSocketUrl, $cts.Token).GetAwaiter().GetResult()
			$requestId = [WebViewDevTools]::NextRequestId
			[WebViewDevTools]::NextRequestId = $requestId + 1
			$request = [WebViewDevTools]::BuildEvaluateRequest($requestId, $expression) | ConvertTo-Json -Depth 6 -Compress
			$sendBytes = [System.Text.Encoding]::UTF8.GetBytes($request)
			$socket.SendAsync([ArraySegment[byte]]::new($sendBytes), [System.Net.WebSockets.WebSocketMessageType]::Text, $true, $cts.Token).GetAwaiter().GetResult() | Out-Null

			$buffer = New-Object byte[] $bufferSize
			while ($true) {
				$received = New-Object System.Text.StringBuilder
				do {
					$result = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $cts.Token).GetAwaiter().GetResult()
					$received.Append([System.Text.Encoding]::UTF8.GetString($buffer, 0, $result.Count)) | Out-Null
				} while (-not $result.EndOfMessage)
				$message = $received.ToString() | ConvertFrom-Json
				if ([WebViewDevTools]::MessageMatchesRequestId($message, $requestId)) {
					return $message
				}
				# Else: an unrelated CDP event notification interleaved on
				# the same socket (no matching id) - keep waiting for this
				# call's own reply, bounded by $cts's deadline.
			}
			# Unreachable (the loop above only ever exits via `return` or an
			# exception the CancellationToken raises once the deadline
			# passes, caught below) - present only because the PowerShell
			# class compiler cannot prove a `while ($true)` loop always
			# returns, and requires every code path to end in a `return`.
			return $null
		}
		catch {
			Write-Verbose "CDP evaluate against $webSocketUrl failed: $($PSItem.ToString())"
			return $null
		}
		finally {
			$cts.Dispose()
			$socket.Dispose()
		}
	}

	# Decodes a raw Evaluate response (or $null, representing a transport
	# failure) into the expression's result, or throws with a specific,
	# loud reason: a transport failure, a top-level CDP protocol error, a
	# missing "result", or - the case this exists to guarantee is never
	# silently swallowed - a JS exception the evaluated expression itself
	# threw (`result.exceptionDetails`). A thrown JS error must never come
	# back to a caller looking like a normal result. Pure function of an
	# already-received response object, so it is unit-testable against
	# synthetic responses without a live socket - see
	# scripts/perf/tests/CdpDriver.Tests.ps1.
	static [psobject] ParseEvaluateResponse([psobject]$response, [string]$expression) {
		if (-not $response) {
			throw "CDP transport failure evaluating '$expression' - no response (connect/send/receive failed, or timed out)"
		}
		if ($response.PSObject.Properties["error"]) {
			throw "CDP protocol error evaluating '$expression': $($response.error | ConvertTo-Json -Depth 6 -Compress)"
		}
		if (-not $response.result) {
			throw "CDP Runtime.evaluate returned no 'result' evaluating '$expression' - raw response: $($response | ConvertTo-Json -Depth 6 -Compress)"
		}
		if ($response.result.exceptionDetails) {
			$details = $response.result.exceptionDetails
			$text = if ($details.exception -and $details.exception.description) { $details.exception.description } elseif ($details.text) { $details.text } else { "unknown JS exception" }
			throw "the evaluated expression threw a JS exception: $text (expression: $expression)"
		}
		return $response.result.result
	}

	# The small usable entry point: attach to a running app's CDP port
	# (launched separately - by hand, or via LaunchWithCdp - with
	# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=$port),
	# poll for its main-window target, evaluate $expression in it, and
	# return the decoded value. Throws (never returns a value that looks
	# normal) for: an elevated caller (see IsElevated), no main-window target
	# found within $timeoutSeconds, or any failure ParseEvaluateResponse
	# raises - including a JS exception the expression itself threw. Uses
	# Evaluate's own fixed 10s deadline for the evaluate call itself - see
	# the 4-argument overload below for a caller-chosen one.
	static [object] EvaluateOnMainWindow([int]$port, [string]$expression, [int]$timeoutSeconds) {
		return [WebViewDevTools]::EvaluateOnMainWindow($port, $expression, $timeoutSeconds, 10)
	}

	# As above, but with a separate, caller-chosen deadline for the
	# Runtime.evaluate call itself ($evaluateTimeoutSeconds) distinct from
	# how long to wait for the main-window target to appear
	# ($waitTimeoutSeconds) - item 13-5, for callers whose expression itself
	# can legitimately take longer than the target-lookup's own 10s default.
	static [object] EvaluateOnMainWindow([int]$port, [string]$expression, [int]$waitTimeoutSeconds, [int]$evaluateTimeoutSeconds) {
		if ([WebViewDevTools]::IsElevated()) {
			throw "WebViewDevTools.EvaluateOnMainWindow: this shell is elevated (Administrator) - WebView2 (Runtime 150+) deliberately ignores WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS for an elevated host process (MicrosoftEdge/WebView2Feedback#5640, #5718), so the CDP port on $port never opens no matter how long this waits. Re-run from a non-elevated shell."
		}
		$deadline = (Get-Date).AddSeconds($waitTimeoutSeconds)
		$wsUrl = $null
		while (-not $wsUrl -and (Get-Date) -lt $deadline) {
			$wsUrl = [WebViewDevTools]::FindMainWindowWebSocketUrl($port)
			if (-not $wsUrl) { Start-Sleep -Milliseconds 500 }
		}
		if (-not $wsUrl) {
			throw "WebViewDevTools.EvaluateOnMainWindow: no CDP main-window target found on port $port within ${waitTimeoutSeconds}s - is the app running with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=${port}?"
		}
		$response = [WebViewDevTools]::Evaluate($wsUrl, $expression, $evaluateTimeoutSeconds)
		$result = [WebViewDevTools]::ParseEvaluateResponse($response, $expression)
		if ($result.PSObject.Properties["value"]) { return $result.value }
		return $null
	}

	# A single-attempt sibling of EvaluateOnMainWindow: looks up the
	# main-window target exactly once (no polling loop) and throws
	# immediately if it is not there yet, rather than waiting up to
	# $waitTimeoutSeconds for it to appear. Item 13-5: this is the contract
	# Measure-EffectsFramePacing.ps1's former private [CdpEvaluator].Evaluate
	# had - it only ever runs against an already-running app, so a missing
	# target is reported at once instead of retried.
	static [object] EvaluateOnMainWindowOnce([int]$port, [string]$expression, [int]$timeoutSeconds) {
		return [WebViewDevTools]::EvaluateOnMainWindowOnce($port, $expression, $timeoutSeconds, 16384)
	}

	# As above, with a caller-chosen receive buffer size - for a caller
	# expecting a large payload (e.g. Measure-EffectsFramePacing.ps1's
	# frame-pacing dump, whose former private [CdpEvaluator] used a 262144B
	# buffer for exactly this call).
	static [object] EvaluateOnMainWindowOnce([int]$port, [string]$expression, [int]$timeoutSeconds, [int]$bufferSize) {
		$wsUrl = [WebViewDevTools]::FindMainWindowWebSocketUrl($port)
		if (-not $wsUrl) {
			throw "WebViewDevTools.EvaluateOnMainWindowOnce: no CDP page target on port $port - is the app running with WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=${port}?"
		}
		$response = [WebViewDevTools]::Evaluate($wsUrl, $expression, $timeoutSeconds, $bufferSize)
		$result = [WebViewDevTools]::ParseEvaluateResponse($response, $expression)
		if ($result.PSObject.Properties["value"]) { return $result.value }
		return $null
	}

	# The visible text of the page behind $webSocketUrl, for checking a page
	# actually rendered rather than an error page or a still-loading shell.
	# Empty string when the page cannot be read at all. Item 13-5: moved
	# from [DevToolsClient]::PageText (scripts/Test-UiCommandAcl.ps1).
	static [string] PageText([string]$webSocketUrl) {
		$response = [WebViewDevTools]::Evaluate($webSocketUrl, "document.body.innerText")
		if (-not $response -or -not $response.result -or $response.result.result.type -ne "string") { return "" }
		return [string]$response.result.result.value
	}

	# Polls PageText until it reports non-empty text that is not just "Loading...",
	# so what follows judges a loaded page rather than the app shell's
	# placeholder. Item 13-5: moved from [DevToolsClient]::WaitForPageText.
	static [string] WaitForPageText([string]$webSocketUrl, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		$text = ""
		while ((Get-Date) -lt $deadline) {
			$text = [WebViewDevTools]::PageText($webSocketUrl)
			if ($text.Length -gt 0 -and $text -notmatch "^\s*Loading\.\.\.\s*$") { return $text }
			Start-Sleep -Milliseconds 500
		}
		return $text
	}

	# The `window.__TAURI_INTERNALS__.invoke(...)` expression InvokeCommand
	# evaluates: calls $command with $commandArgs (an empty object when
	# $commandArgs is $null/empty), resolving to `{ok,value,error}`, and -
	# when $pendingMs is greater than 0 - racing that against a timer that
	# resolves to `{ok:true, value:<Pending sentinel>}` first for a command
	# that legitimately hangs (see InvokeCommand's own doc comment). Pure -
	# unit tested against synthetic arguments in
	# scripts/perf/tests/CdpDriver.Tests.ps1, no live socket needed. Item
	# 13-5: extracted out of InvokeCommand so the expression it builds is
	# testable on its own.
	static [string] BuildInvokeCommandExpression([string]$command, [hashtable]$commandArgs, [int]$pendingMs) {
		$argsJson = ($commandArgs | ConvertTo-Json -Depth 6 -Compress)
		if (-not $commandArgs -or $commandArgs.Count -eq 0) { $argsJson = "{}" }
		$call = "window.__TAURI_INTERNALS__.invoke('$command', $argsJson)" + `
			".then(function (value) { return { ok: true, value: value === undefined ? null : value }; })" + `
			".catch(function (error) { return { ok: false, error: String(error && error.message ? error.message : error) }; })"
		if ($pendingMs -gt 0) {
			$call = "Promise.race([$call, new Promise(function (resolve) { setTimeout(function () " + `
				"{ resolve({ ok: true, value: '$([WebViewDevTools]::Pending)' }); }, $pendingMs); })])"
		}
		return "$call.then(function (result) { return JSON.stringify(result); })"
	}

	# Calls a Tauri command in the page's own context, exactly as the
	# frontend does (`@tauri-apps/api`'s invoke() is a thin wrapper over this
	# global). Returns @{ ok = $bool; value = <parsed>; error = <string> };
	# `ok = $false` with a $null error means the page could not be reached or
	# the response could not be decoded (a transport/protocol failure) rather
	# than a command that ran and reported failure itself. Item 13-5: moved
	# from [DevToolsClient]::InvokeCommand (scripts/Test-UiCommandAcl.ps1).
	static [hashtable] InvokeCommand([string]$webSocketUrl, [string]$command, [hashtable]$commandArgs) {
		return [WebViewDevTools]::InvokeCommand($webSocketUrl, $command, $commandArgs, 0)
	}

	# As above, but stops waiting after $pendingMs and reports
	# `value = [WebViewDevTools]::Pending`. The ACL is checked before the
	# command body runs and refuses synchronously, so a call that is still
	# pending was certainly not refused - which is the only way to check a
	# command that blocks on the OS (e.g. `current_location` waits on the
	# Windows Geolocator, which can outlast any sensible deadline on a
	# machine with no fix). $pendingMs = 0 means "no pending race" (the
	# 3-argument overload above).
	static [hashtable] InvokeCommand([string]$webSocketUrl, [string]$command, [hashtable]$commandArgs, [int]$pendingMs) {
		$expression = [WebViewDevTools]::BuildInvokeCommandExpression($command, $commandArgs, $pendingMs)

		try {
			$response = [WebViewDevTools]::Evaluate($webSocketUrl, $expression, 20)
			$parsed = [WebViewDevTools]::ParseEvaluateResponse($response, $expression)
			if (-not $parsed -or $parsed.type -ne "string") {
				return @{ ok = $false; value = $null; error = $null }
			}
			$decoded = $parsed.value | ConvertFrom-Json
			return @{ ok = [bool]$decoded.ok; value = $decoded.value; error = $decoded.error }
		}
		catch {
			Write-Verbose "CDP InvokeCommand '$command' against $webSocketUrl failed: $($PSItem.ToString())"
			return @{ ok = $false; value = $null; error = $null }
		}
	}
}
