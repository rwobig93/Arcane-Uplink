using module '..\CdpDriver.psm1'

<#
.SYNOPSIS
	Pester spec for the pure logic in [WebViewDevTools] (scripts/perf/CdpDriver.psm1,
	item 10-4): CDP main-window target selection from a raw `/json` list,
	Runtime.evaluate request/response id correlation, and response/exception
	parsing. No live app, agent, socket or process - every input is
	synthetic.

.DESCRIPTION
	Imported directly via `using module`, the same way
	scripts/perf/tests/PerfCommon.Tests.ps1 imports PerfCommon.psm1: this
	module is nothing but class declarations - no top-level executable code
	to strip out via scripts/perf/tests/PerfScriptClassLoader.psm1's
	scratch-file trick (that trick exists only for the Measure-*.ps1 harness
	*scripts*, which have a live-process script body after their own
	`#region Classes` block).
#>

Describe "WebViewDevTools.SelectMainWindowTarget" {
	It "picks the first page target whose url is not a widget window" {
		$targets = @(
			[pscustomobject]@{ type = "page"; url = "http://localhost/widget/abc-123"; webSocketDebuggerUrl = "ws://widget" },
			[pscustomobject]@{ type = "page"; url = "http://localhost/"; webSocketDebuggerUrl = "ws://main" }
		)
		$result = [WebViewDevTools]::SelectMainWindowTarget($targets)
		$result.webSocketDebuggerUrl | Should Be "ws://main"
	}

	It "ignores non-page target types (e.g. a background/service-worker target)" {
		$targets = @(
			[pscustomobject]@{ type = "service_worker"; url = "http://localhost/"; webSocketDebuggerUrl = "ws://sw" },
			[pscustomobject]@{ type = "page"; url = "http://localhost/"; webSocketDebuggerUrl = "ws://main" }
		)
		$result = [WebViewDevTools]::SelectMainWindowTarget($targets)
		$result.webSocketDebuggerUrl | Should Be "ws://main"
	}

	It "returns null when every page target is a widget window" {
		$targets = @(
			[pscustomobject]@{ type = "page"; url = "http://localhost/widget/1"; webSocketDebuggerUrl = "ws://w1" },
			[pscustomobject]@{ type = "page"; url = "http://localhost/widget/2"; webSocketDebuggerUrl = "ws://w2" }
		)
		[WebViewDevTools]::SelectMainWindowTarget($targets) | Should Be $null
	}

	It "returns null for a null or empty target list" {
		[WebViewDevTools]::SelectMainWindowTarget($null) | Should Be $null
		[WebViewDevTools]::SelectMainWindowTarget(@()) | Should Be $null
	}
}

Describe "WebViewDevTools.BuildEvaluateRequest" {
	It "builds a Runtime.evaluate request carrying the given id and expression" {
		$request = [WebViewDevTools]::BuildEvaluateRequest(7, "1 + 1")
		$request.id | Should Be 7
		$request.method | Should Be "Runtime.evaluate"
		$request.params.expression | Should Be "1 + 1"
		$request.params.awaitPromise | Should Be $true
		$request.params.returnByValue | Should Be $true
	}
}

Describe "WebViewDevTools.MessageMatchesRequestId" {
	It "matches a reply whose id equals the request id" {
		$message = [pscustomobject]@{ id = 5; result = @{} }
		[WebViewDevTools]::MessageMatchesRequestId($message, 5) | Should Be $true
	}

	It "does not match a reply to a different id" {
		$message = [pscustomobject]@{ id = 6; result = @{} }
		[WebViewDevTools]::MessageMatchesRequestId($message, 5) | Should Be $false
	}

	It "does not match an asynchronous CDP event notification (no id field at all)" {
		$notification = [pscustomobject]@{ method = "Runtime.consoleAPICalled"; params = @{} }
		[WebViewDevTools]::MessageMatchesRequestId($notification, 5) | Should Be $false
	}

	It "does not match a null message" {
		[WebViewDevTools]::MessageMatchesRequestId($null, 5) | Should Be $false
	}
}

Describe "WebViewDevTools.ParseEvaluateResponse" {
	It "returns the decoded result for a successful response" {
		$response = [pscustomobject]@{
			id     = 1
			result = [pscustomobject]@{
				result = [pscustomobject]@{ type = "string"; value = "hello" }
			}
		}
		$parsed = [WebViewDevTools]::ParseEvaluateResponse($response, "expr")
		$parsed.value | Should Be "hello"
	}

	It "throws - never returns - when a null response represents a transport failure" {
		{ [WebViewDevTools]::ParseEvaluateResponse($null, "expr") } | Should Throw
	}

	It "throws with the JS exception's own description - a thrown JS error must never come back as a normal result" {
		$response = [pscustomobject]@{
			id     = 1
			result = [pscustomobject]@{
				exceptionDetails = [pscustomobject]@{
					text      = "Uncaught"
					exception = [pscustomobject]@{ description = "Error: boom" }
				}
			}
		}
		try {
			[WebViewDevTools]::ParseEvaluateResponse($response, "throw new Error('boom')") | Out-Null
			throw "expected ParseEvaluateResponse to throw"
		}
		catch {
			$_.Exception.Message | Should Match "boom"
		}
	}

	It "throws on a top-level CDP protocol error" {
		$response = [pscustomobject]@{ id = 1; error = [pscustomobject]@{ code = -32000; message = "no such target" } }
		{ [WebViewDevTools]::ParseEvaluateResponse($response, "expr") } | Should Throw
	}

	It "throws when the response has no result at all" {
		$response = [pscustomobject]@{ id = 1 }
		{ [WebViewDevTools]::ParseEvaluateResponse($response, "expr") } | Should Throw
	}
}

Describe "WebViewDevTools.BrowserArguments" {
	It "formats the CDP remote-debugging-port argument for the given port" {
		[WebViewDevTools]::BrowserArguments(17845) | Should Be "--remote-debugging-port=17845"
	}
}

# Item 13-5: FindPage/FilterPageTargets generalise what used to be private,
# port-specific logic in scripts/Test-UiCommandAcl.ps1's [DevToolsClient]
# (Pages()/FindPage($pattern)) - synthetic target lists only, no live port.
Describe "WebViewDevTools.FilterPageTargets" {
	It "keeps only 'page' type targets" {
		$targets = @(
			[pscustomobject]@{ type = "page"; url = "http://localhost/" },
			[pscustomobject]@{ type = "service_worker"; url = "http://localhost/sw" },
			[pscustomobject]@{ type = "page"; url = "http://localhost/widget/1" }
		)
		$pages = [WebViewDevTools]::FilterPageTargets($targets)
		$pages.Count | Should Be 2
	}

	It "returns an empty array (not null) for a null target list" {
		$pages = [WebViewDevTools]::FilterPageTargets($null)
		$pages.Count | Should Be 0
	}

	It "returns an empty array (not null) for an empty target list" {
		$pages = [WebViewDevTools]::FilterPageTargets(@())
		$pages.Count | Should Be 0
	}
}

Describe "WebViewDevTools.FindPage" {
	It "matches a target whose url matches the wildcard pattern" {
		$targets = @(
			[pscustomobject]@{ url = "http://localhost/"; webSocketDebuggerUrl = "ws://main" },
			[pscustomobject]@{ url = "http://localhost/widget/abc-123"; webSocketDebuggerUrl = "ws://widget" }
		)
		$match = [WebViewDevTools]::FindPage($targets, "*/widget/*")
		$match.webSocketDebuggerUrl | Should Be "ws://widget"
	}

	It "matches a specific widget id pattern and ignores a different widget id" {
		$targets = @(
			[pscustomobject]@{ url = "http://localhost/widget/aaa"; webSocketDebuggerUrl = "ws://a" },
			[pscustomobject]@{ url = "http://localhost/widget/bbb"; webSocketDebuggerUrl = "ws://b" }
		)
		$match = [WebViewDevTools]::FindPage($targets, "*/widget/bbb*")
		$match.webSocketDebuggerUrl | Should Be "ws://b"
	}

	It "returns null when nothing matches the pattern - proving the pattern is actually applied, not ignored" {
		$targets = @(
			[pscustomobject]@{ url = "http://localhost/"; webSocketDebuggerUrl = "ws://main" }
		)
		[WebViewDevTools]::FindPage($targets, "*/widget/*") | Should Be $null
	}

	It "returns null for a null or empty target list" {
		[WebViewDevTools]::FindPage($null, "*") | Should Be $null
		[WebViewDevTools]::FindPage(@(), "*") | Should Be $null
	}
}

# Item 13-5: InvokeCommand's expression-building moved from
# scripts/Test-UiCommandAcl.ps1's [DevToolsClient]::InvokeCommand - pure
# string building, no live socket.
Describe "WebViewDevTools.BuildInvokeCommandExpression" {
	It "invokes the named Tauri command with its JSON-encoded arguments" {
		$expression = [WebViewDevTools]::BuildInvokeCommandExpression("widget_get", @{ id = "abc-123" }, 0)
		$expression | Should Match ([regex]::Escape("window.__TAURI_INTERNALS__.invoke('widget_get', {"))
		$expression | Should Match ([regex]::Escape('"id":"abc-123"'))
	}

	It "encodes empty/null args as an empty object, never an empty string" {
		$withEmptyHashtable = [WebViewDevTools]::BuildInvokeCommandExpression("agent_status", @{}, 0)
		$withEmptyHashtable | Should Match ([regex]::Escape("invoke('agent_status', {})"))

		$withNullArgs = [WebViewDevTools]::BuildInvokeCommandExpression("agent_status", $null, 0)
		$withNullArgs | Should Match ([regex]::Escape("invoke('agent_status', {})"))
	}

	It "does not race a pending timer when pendingMs is 0" {
		$expression = [WebViewDevTools]::BuildInvokeCommandExpression("agent_status", @{}, 0)
		$expression | Should Not Match "Promise.race"
	}

	It "races a pending timer resolving to the Pending sentinel when pendingMs is greater than 0" {
		$expression = [WebViewDevTools]::BuildInvokeCommandExpression("current_location", @{}, 4000)
		$expression | Should Match "Promise.race"
		$expression | Should Match ([regex]::Escape("setTimeout(function ()"))
		$expression | Should Match ([regex]::Escape("value: '$([WebViewDevTools]::Pending)'"))
		$expression | Should Match ([regex]::Escape(", 4000)"))
	}

	It "always resolves via JSON.stringify, so InvokeCommand can decode a string result" {
		$expression = [WebViewDevTools]::BuildInvokeCommandExpression("agent_status", @{}, 0)
		$expression | Should Match ([regex]::Escape(".then(function (result) { return JSON.stringify(result); })"))
	}
}

Describe "WebViewDevTools.Pending sentinel" {
	It "is a distinct, recognisable string - never `$null`, never a plausible real command value" {
		[WebViewDevTools]::Pending | Should Be "<pending>"
	}
}
