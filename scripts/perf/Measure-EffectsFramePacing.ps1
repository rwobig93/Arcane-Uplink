<#
.SYNOPSIS
	Measures the ambient effects scene's real frame pacing in a running
	Arcane Uplink window, and whether the 1s pillar snapshot disturbs it
	(item 9-16).

.DESCRIPTION
	Measure-UiPerf.ps1 deliberately reports CPU and RSS only, and its NOTES
	say frame rate "must be read from WebView devtools" because the app does
	not expose its rolling FPS to a native caller. This script is that
	reader, and nothing else: it attaches to an already-running window over
	the WebView2 CDP endpoint and samples, in-page:

	  - every ambient-scene render, by wrapping WebGL drawArrays/drawElements
	    on the rendering-context prototypes (the scene is the only WebGL
	    drawer in the main window, and one render is one batch of draw calls),
	  - the display's own vsync cadence, from raw requestAnimationFrame
	    deltas, so a scene interval can be read in whole vsyncs,
	  - React commits, as MutationObserver bursts, so the intervals that
	    contain a commit can be compared against the ones that do not,
	  - <canvas> construction, which counts uPlot chart rebuilds - a chart
	    that is rebuilt rather than re-fed shows up here once per snapshot
	    per chart.

	Read-only: it installs instrumentation, samples, then restores every
	wrapped global. It never launches, closes or writes to the app, beyond
	the optional -Route click.

	The app must already be running with
	WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<Port>,
	from a NON-elevated shell - the same requirement Measure-WidgetPerf.ps1's
	[WebViewDevTools] documents.

.PARAMETER Port
	CDP port the running window was launched with. Default 17845, matching
	Measure-WidgetPerf.ps1's [WebViewDevTools]::Port.

.PARAMETER Seconds
	Sampling window length. Default 60 - long enough for 60 snapshots.

.PARAMETER Route
	Optional route to click to first (e.g. "/resources"). Omitted means
	"measure whatever is on screen".

.PARAMETER Label
	Free-text label recorded in the JSON and the filename, e.g. "before".

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-EffectsFramePacing.ps1 -Route /resources -Label before

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-EffectsFramePacing.ps1 (item 9-16)

	Results land in the gitignored target/perf/results/, like the other
	scripts/perf harnesses.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[int]$Port = 17845,

	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 600)]
	[int]$Seconds = 60,

	[Parameter(Mandatory = $false)]
	[string]$Route = "",

	[Parameter(Mandatory = $false)]
	[string]$Label = "unlabelled"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

#region CDP transport

# One-shot Runtime.evaluate over the window's CDP endpoint. Deliberately one
# connection per call: every expression here is a single fast round trip, and
# the probe's own state lives on `window.__effectsPacing`, so it survives
# between calls without a persistent socket.
class CdpEvaluator {
	[int]$Port

	CdpEvaluator([int]$port) {
		$this.Port = $port
	}

	[string] FindMainWindowWebSocketUrl() {
		try {
			$targets = Invoke-RestMethod -Uri "http://127.0.0.1:$($this.Port)/json" -TimeoutSec 3 -ErrorAction Stop
			foreach ($target in $targets) {
				if ($target.type -eq "page" -and $target.url -notlike "*/widget/*") { return [string]$target.webSocketDebuggerUrl }
			}
			return $null
		}
		catch {
			return $null
		}
	}

	# Returns the expression's value, or throws with the page-side reason.
	# Never returns a silent $null for a failed evaluate: a measurement that
	# did not run must not be reported as an empty measurement.
	[object] Evaluate([string]$expression, [int]$timeoutSeconds) {
		$url = $this.FindMainWindowWebSocketUrl()
		if (-not $url) { throw "no CDP page target on port $($this.Port) - is the app running with --remote-debugging-port=$($this.Port)?" }

		$socket = [System.Net.WebSockets.ClientWebSocket]::new()
		$cts = [System.Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($timeoutSeconds))
		try {
			$socket.ConnectAsync([uri]$url, $cts.Token).GetAwaiter().GetResult()
			$request = @{
				id     = 1
				method = "Runtime.evaluate"
				params = @{ expression = $expression; awaitPromise = $true; returnByValue = $true }
			} | ConvertTo-Json -Depth 6 -Compress
			$bytes = [System.Text.Encoding]::UTF8.GetBytes($request)
			$socket.SendAsync([ArraySegment[byte]]::new($bytes), [System.Net.WebSockets.WebSocketMessageType]::Text, $true, $cts.Token).GetAwaiter().GetResult() | Out-Null

			$buffer = New-Object byte[] 262144
			$received = New-Object System.Text.StringBuilder
			do {
				$chunk = $socket.ReceiveAsync([ArraySegment[byte]]::new($buffer), $cts.Token).GetAwaiter().GetResult()
				$received.Append([System.Text.Encoding]::UTF8.GetString($buffer, 0, $chunk.Count)) | Out-Null
			} while (-not $chunk.EndOfMessage)

			$response = $received.ToString() | ConvertFrom-Json
			if ($response.PSObject.Properties.Name -contains "error") { throw "CDP error: $($response.error | ConvertTo-Json -Compress)" }
			if ($response.result.PSObject.Properties.Name -contains "exceptionDetails") { throw "page exception: $($response.result.exceptionDetails | ConvertTo-Json -Depth 5 -Compress)" }
			return $response.result.result.value
		}
		finally {
			$socket.Dispose()
			$cts.Dispose()
		}
	}
}

#endregion

#region In-page probe

class FramePacingProbe {
	[CdpEvaluator]$Cdp

	FramePacingProbe([CdpEvaluator]$cdp) {
		$this.Cdp = $cdp
	}

	# Clicks the sidebar link for `route`. Returns what happened, so a caller
	# can report "route not reachable" rather than silently measuring the
	# wrong screen.
	[string] NavigateTo([string]$route) {
		$script = @"
(function(){
	if (location.pathname === '$route') return 'already on ' + location.pathname;
	var links = Array.prototype.slice.call(document.querySelectorAll('a'));
	var match = links.filter(function(a){ return a.getAttribute('href') === '$route'; });
	if (!match.length) return 'no link for $route';
	match[0].click();
	return 'clicked $route';
})()
"@
		return [string]$this.Cdp.Evaluate($script, 20)
	}

	[string] Install() {
		$script = @'
(function(){
	if (window.__effectsPacing && window.__effectsPacing.stop) window.__effectsPacing.stop();
	var probe = { t0: performance.now(), scene: [], vsync: [], canvases: [], commits: [], lastDraw: null, restores: [] };
	window.__effectsPacing = probe;

	var prototypes = [
		window.WebGL2RenderingContext && WebGL2RenderingContext.prototype,
		window.WebGLRenderingContext && WebGLRenderingContext.prototype
	].filter(Boolean);
	prototypes.forEach(function(target){
		['drawArrays', 'drawElements'].forEach(function(method){
			if (!target[method]) return;
			var original = target[method];
			probe.restores.push([target, method, original]);
			target[method] = function(){
				var now = performance.now();
				// A scene render is a burst of draw calls; only the first call
				// in a burst starts a new frame.
				if (probe.lastDraw === null || now - probe.lastDraw > 2) probe.scene.push(Math.round((now - probe.t0) * 1000) / 1000);
				probe.lastDraw = now;
				return original.apply(this, arguments);
			};
		});
	});

	var raf = window.requestAnimationFrame.bind(window);
	var tick = function(timestamp){ probe.vsync.push(Math.round((timestamp - probe.t0) * 1000) / 1000); probe.rafId = raf(tick); };
	probe.rafId = raf(tick);

	var observer = new MutationObserver(function(records){ probe.commits.push([Math.round((performance.now() - probe.t0) * 1000) / 1000, records.length]); });
	observer.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
	probe.observer = observer;

	var createElement = document.createElement.bind(document);
	probe.createElement = createElement;
	document.createElement = function(tag){
		if (String(tag).toLowerCase() === 'canvas') probe.canvases.push(Math.round((performance.now() - probe.t0) * 1000) / 1000);
		return createElement.apply(document, arguments);
	};

	probe.stop = function(){
		probe.restores.forEach(function(entry){ entry[0][entry[1]] = entry[2]; });
		document.createElement = probe.createElement;
		if (probe.observer) probe.observer.disconnect();
		cancelAnimationFrame(probe.rafId);
	};
	return 'installed on ' + prototypes.length + ' WebGL prototype(s)';
})()
'@
		return [string]$this.Cdp.Evaluate($script, 30)
	}

	[psobject] Dump() {
		$script = @'
(function(){
	var probe = window.__effectsPacing;
	if (!probe) return JSON.stringify({ error: 'probe was never installed' });
	probe.stop();
	return JSON.stringify({
		route: location.pathname,
		viewport: { width: innerWidth, height: innerHeight, dpr: devicePixelRatio },
		scene: probe.scene,
		vsync: probe.vsync,
		canvases: probe.canvases,
		commits: probe.commits
	});
})()
'@
		$raw = [string]$this.Cdp.Evaluate($script, 120)
		return $raw | ConvertFrom-Json
	}
}

#endregion

#region Report

class PacingReport {
	[string]$Label
	[string]$Route
	[psobject]$Viewport
	[int]$Seconds
	[psobject]$Vsync
	[psobject]$Scene
	[psobject]$AtCommit
	[psobject]$AwayFromCommit
	[int]$ChartRebuilds
	[int]$CommitBursts
	[string]$CapturedUtc

	# An empty sample set reports nulls, never zeros - a measurement that did
	# not happen is unknown, not "0 ms".
	static [psobject] Percentiles([double[]]$values) {
		if ($values.Count -eq 0) { return [pscustomobject]@{ count = 0; mean = $null; p50 = $null; p90 = $null; p99 = $null; max = $null } }
		$sorted = [double[]]($values | Sort-Object)
		$at = { param($q) $sorted[[Math]::Min($sorted.Count - 1, [int][Math]::Floor($q * $sorted.Count))] }
		return [pscustomobject]@{
			count = $sorted.Count
			mean  = [Math]::Round((($sorted | Measure-Object -Sum).Sum / $sorted.Count), 2)
			p50   = [Math]::Round((& $at 0.5), 2)
			p90   = [Math]::Round((& $at 0.9), 2)
			p99   = [Math]::Round((& $at 0.99), 2)
			max   = [Math]::Round($sorted[$sorted.Count - 1], 2)
		}
	}

	static [double[]] Intervals([double[]]$timestamps) {
		$out = New-Object System.Collections.Generic.List[double]
		for ($i = 1; $i -lt $timestamps.Count; $i++) { $out.Add($timestamps[$i] - $timestamps[$i - 1]) }
		return [double[]]$out.ToArray()
	}

	# Commit bursts: the first mutation record of each group separated by more
	# than 200ms from the previous one - i.e. one React commit, not the dozens
	# of mutation records it produces.
	static [double[]] BurstStarts([object[]]$commits) {
		$starts = New-Object System.Collections.Generic.List[double]
		foreach ($commit in $commits) {
			$at = [double]$commit[0]
			if ($starts.Count -eq 0 -or ($at - $starts[$starts.Count - 1]) -gt 200) { $starts.Add($at) }
		}
		return [double[]]$starts.ToArray()
	}

	static [PacingReport] FromSamples([psobject]$samples, [string]$label, [int]$seconds) {
		$report = [PacingReport]::new()
		$report.Label = $label
		$report.Route = $samples.route
		$report.Viewport = $samples.viewport
		$report.Seconds = $seconds
		$report.CapturedUtc = (Get-Date).ToUniversalTime().ToString("o")

		$sceneAt = [double[]]$samples.scene
		$report.Vsync = [PacingReport]::Percentiles([PacingReport]::Intervals([double[]]$samples.vsync))
		$sceneIntervals = [PacingReport]::Intervals($sceneAt)
		$report.Scene = [PacingReport]::Percentiles($sceneIntervals)

		$starts = [PacingReport]::BurstStarts(@($samples.commits))
		$report.CommitBursts = $starts.Count
		$report.ChartRebuilds = @($samples.canvases).Count

		$near = New-Object System.Collections.Generic.List[double]
		$far = New-Object System.Collections.Generic.List[double]
		for ($i = 0; $i -lt $sceneIntervals.Count; $i++) {
			$from = $sceneAt[$i]
			$to = $sceneAt[$i + 1]
			$contains = $false
			foreach ($start in $starts) { if ($start -ge $from -and $start -le ($to + 20)) { $contains = $true; break } }
			if ($contains) { $near.Add($sceneIntervals[$i]) } else { $far.Add($sceneIntervals[$i]) }
		}
		$report.AtCommit = [PacingReport]::Percentiles([double[]]$near.ToArray())
		$report.AwayFromCommit = [PacingReport]::Percentiles([double[]]$far.ToArray())
		return $report
	}

	[string] Write([string]$repoRoot) {
		$dir = Join-Path $repoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $dir | Out-Null
		$name = "effects-frame-pacing-$($this.Label)-$((Get-Date).ToString('yyyyMMdd-HHmmss')).json"
		$path = Join-Path $dir $name
		$this | ConvertTo-Json -Depth 8 | Set-Content -Path $path -Encoding UTF8
		return $path
	}
}

#endregion

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$cdp = [CdpEvaluator]::new($Port)
$probe = [FramePacingProbe]::new($cdp)

if ($Route) {
	$navigation = $probe.NavigateTo($Route)
	Write-Host "navigation: $navigation"
	if ($navigation -like "no link*") { throw $navigation }
	Start-Sleep -Seconds 4
}

Write-Host "probe: $($probe.Install())"
Write-Host "sampling for $Seconds s ..."
Start-Sleep -Seconds $Seconds
$samples = $probe.Dump()
if ($samples.PSObject.Properties.Name -contains "error") { throw $samples.error }

$report = [PacingReport]::FromSamples($samples, $Label, $Seconds)
$path = $report.Write($repoRoot)

Write-Host ""
Write-Host "route            : $($report.Route) at $($report.Viewport.width)x$($report.Viewport.height)"
Write-Host "vsync interval   : mean $($report.Vsync.mean) ms (p50 $($report.Vsync.p50))"
Write-Host "scene interval   : mean $($report.Scene.mean) ms  p50 $($report.Scene.p50)  p90 $($report.Scene.p90)  max $($report.Scene.max)  over $($report.Scene.count) frames"
Write-Host "  at a commit    : mean $($report.AtCommit.mean) ms  p50 $($report.AtCommit.p50)  max $($report.AtCommit.max)  (n=$($report.AtCommit.count))"
Write-Host "  away from one  : mean $($report.AwayFromCommit.mean) ms  p50 $($report.AwayFromCommit.p50)  max $($report.AwayFromCommit.max)  (n=$($report.AwayFromCommit.count))"
Write-Host "commit bursts    : $($report.CommitBursts)"
Write-Host "chart rebuilds   : $($report.ChartRebuilds) (<canvas> constructions - steady state should be 0)"
Write-Host "wrote $path"
