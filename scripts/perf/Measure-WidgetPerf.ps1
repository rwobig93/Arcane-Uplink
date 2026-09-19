using module '.\PerfCommon.psm1'

<#
.SYNOPSIS
	Measures the CPU and RSS a desktop widget window family (item 6-13/6-14)
	adds to the Arcane Uplink UI process tree, against item 6-17's per-widget
	budget (<=80MB RSS, <=1% of one core at a 1s update).

.DESCRIPTION
	Widget windows are extra `msedgewebview2.exe` processes that
	scripts/perf/Measure-UiPerf.ps1's [UiProcessSampler] already discovers by
	bundle identifier - it cannot tell one window's subprocess apart from
	another's. So this script measures by difference instead of by process:
	it seeds `<app config dir>/widgets.json` (ui/src-tauri/src/widgets/config.rs)
	with exactly N widgets of one kind/mode, restarts the UI, samples the
	*whole* process tree's total CPU and RSS with the main window hidden to
	the tray (as Measure-UiPerf.ps1's own hidden-state budget does), repeats
	for N = 0, 1, 2 and 4, and reports (total(N) - total(0)) / N as the
	per-widget cost. WebView2 shares its browser/GPU processes across every
	window in the same app, so this amortised number - not a single window's
	own RSS - is what the budget is measured against; it also means the
	per-widget cost is expected to fall as N rises, not stay constant.

	The user's real widgets.json is backed up before the first write and
	restored afterwards (even on failure), so running this never loses a
	real widget layout. The UI process (and its WebView2 children) is
	stopped and restarted once per N so each measurement starts from a
	clean, cold process tree - never left running when the script exits.

	Needs a UI exe with an embedded frontend (`pnpm --dir ui tauri build
	--no-bundle`; a plain `cargo xtask build` exe loads the Vite dev URL and
	is refused unless a dev server is listening - see [WidgetRunPreflight])
	and a running agent. Each window also records a per-process breakdown
	([ProcessBreakdown] in PerfCommon.psm1) and the visible app windows. Unless
	-SkipAgent is passed, this script starts `target/dev-agent/uplink-agent.exe`
	itself (the same location `cargo xtask agent` runs from, so a
	developer's own foreground agent is never fought over the same exe path)
	against a scratch data directory, and stops it afterwards - unless an
	agent process is already running, in which case it is left alone
	(assumed to be the developer's own).

.PARAMETER Kind
	Widget type kind from ui/src/features/widgets/registry (full,
	compact-horizontal or compact-vertical).

.PARAMETER Mode
	Widget layering mode (window, always-on-top or on-desktop - the CLI
	spelling; written to widgets.json as WidgetMode's camelCase form).

.PARAMETER Counts
	Widget counts to measure. Default 0, 1, 2, 4 (0 is the required
	baseline the per-widget cost is measured against).

.PARAMETER WindowSeconds
	Length of each sampling window, once per N. Default 30 (shorter than
	Measure-UiPerf.ps1's default 60 because this script multiplies the
	window by every N in -Counts).

.PARAMETER Repeats
	Sampling windows per N (median + spread). Default 1, because each
	repeat re-launches the whole app; raise it for a less noisy number.

.PARAMETER UiExe
	Path to uplink-ui's executable. Defaults to target/release/uplink-ui.exe,
	falling back to target/debug/uplink-ui.exe.

.PARAMETER AgentExe
	Path to uplink-agent's executable, for the auto-started agent (see
	-SkipAgent). Defaults to target/dev-agent/uplink-agent.exe, falling back
	to target/debug then target/release.

.PARAMETER SkipAgent
	Do not start or stop an agent - use whatever is already running (or
	none, if the widget kind under test tolerates a disconnected feed).

.PARAMETER SettleSeconds
	Wait after launch/hide before sampling starts, so first-paint and
	WebView2 subprocess spin-up are excluded from the window. Default 8.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind full -Mode window

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/perf/Measure-WidgetPerf.ps1 -Kind compact-horizontal -Mode always-on-top -Counts 0,1,4 -Repeats 3

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/Measure-WidgetPerf.ps1 (item 6-17)

	Reuses Logger/ScriptControl/MachineState/UiProcessSampler from
	PerfCommon.psm1 (item 6-17, extracted from Measure-UiPerf.ps1's item 4-4
	implementation) rather than duplicating them - see that module's own doc
	comment for why it is a `.psm1` imported with `using module` and not a
	dot-sourced `.ps1`.

	"Hidden to tray" here means the main window is not visible - achieved
	with a direct ShowWindow(SW_HIDE) call on its native handle, not by
	driving the app's own close-to-tray feature (Settings -> tray). The two
	are not the same code path (see ui/src-tauri/src/widgets/manager.rs's
	`main_hidden`), but with the shipped default
	`keepOpenWhenMainClosed: true`, `main_hidden` is a no-op for widget
	visibility either way, and the per-widget number this script reports is
	a *difference* between two runs that both hide the main window the same
	way - the main window's own hidden-state cost is common to every N and
	cancels out.
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("full", "compact-horizontal", "compact-vertical")]
	[string]$Kind = "full",

	[Parameter(Mandatory = $false)]
	[ValidateSet("window", "always-on-top", "on-desktop")]
	[string]$Mode = "window",

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[int[]]$Counts = @(0, 1, 2, 4),

	[Parameter(Mandatory = $false)]
	[ValidateRange(5, 3600)]
	[int]$WindowSeconds = 30,

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 20)]
	[int]$Repeats = 1,

	[Parameter(Mandatory = $false)]
	[string]$UiExe,

	[Parameter(Mandatory = $false)]
	[string]$AgentExe,

	[Parameter(Mandatory = $false)]
	[switch]$SkipAgent,

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 120)]
	[int]$SettleSeconds = 8
)

#region Classes

# Default window sizes match each kind's `defaultSize` in
# ui/src/features/widgets/registry/**/index.ts - not readable from Rust or
# from widgets.json itself (kind/settings are opaque to the Rust config
# model; see config.rs's own doc comment), so mirrored here deliberately.
class WidgetKindSizes {
	static [hashtable]$Sizes = @{
		"full"               = @{ width = 720; height = 110 }
		"compact-horizontal" = @{ width = 320; height = 64 }
		"compact-vertical"   = @{ width = 140; height = 260 }
	}
}

# Writes N widgets.json entries of one kind/mode and restores the operator's
# real file afterwards. `WidgetConfig`/`WidgetsFile` shapes match
# ui/src-tauri/src/widgets/config.rs exactly (camelCase, x/y omitted so they
# default to `None` and the OS picks the first position).
class WidgetConfigWriter {
	[string]$Path
	[string]$BackupPath
	[bool]$HadOriginal

	WidgetConfigWriter([string]$path) {
		$this.Path = $path
		$this.BackupPath = "$path.perf-backup"
		$this.HadOriginal = $false
	}

	static [string] ModeJson([string]$mode) {
		if ($mode -eq "window") { return "window" }
		if ($mode -eq "always-on-top") { return "alwaysOnTop" }
		if ($mode -eq "on-desktop") { return "onDesktop" }
		throw "unknown widget mode '$mode'"
	}

	[void] Backup() {
		if (Test-Path $this.Path) {
			$this.HadOriginal = $true
			Copy-Item -Path $this.Path -Destination $this.BackupPath -Force
			[Logger]::Logger.Log("backed up existing widgets.json to $($this.BackupPath)", "DarkGray")
		}
		else {
			$this.HadOriginal = $false
		}
	}

	[void] Restore() {
		$dir = Split-Path -Parent $this.Path
		if ($this.HadOriginal) {
			Copy-Item -Path $this.BackupPath -Destination $this.Path -Force
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
			[Logger]::Logger.Log("restored the original widgets.json", "DarkGray")
		}
		elseif (Test-Path $this.Path) {
			Remove-Item -Path $this.Path -Force -ErrorAction SilentlyContinue
			[Logger]::Logger.Log("removed the widgets.json this run created (none existed before)", "DarkGray")
		}
		if ((Test-Path $this.BackupPath)) {
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
		}
	}

	[void] WriteWidgets([string]$kind, [string]$mode, [int]$count) {
		$dir = Split-Path -Parent $this.Path
		New-Item -ItemType Directory -Force -Path $dir | Out-Null
		$size = [WidgetKindSizes]::Sizes[$kind]
		$modeJson = [WidgetConfigWriter]::ModeJson($mode)
		$widgets = @()
		for ($i = 0; $i -lt $count; $i++) {
			$widgets += [ordered]@{
				id       = "perf-$i"
				kind     = $kind
				mode     = $modeJson
				open     = $true
				geometry = [ordered]@{ width = $size.width; height = $size.height }
				settings = $null
			}
		}
		$file = [ordered]@{
			version                = 1
			keepOpenWhenMainClosed = $true
			widgets                = @($widgets)
		}
		$json = $file | ConvertTo-Json -Depth 8
		# No BOM: serde_json (config.rs's ConfigStore::load) does not skip a
		# leading byte-order mark, so a BOM'd file would be treated as
		# corrupt and moved aside to widgets.json.bad.
		[System.IO.File]::WriteAllText($this.Path, $json, (New-Object System.Text.UTF8Encoding($false)))
	}
}

# Starts/stops the UI process tree and (unless -SkipAgent) a scratch agent,
# so every N in -Counts measures a fresh, cold process tree.
class WidgetProcessController {
	[string]$UiExe
	[string]$AgentExe
	[bool]$SkipAgent
	[bool]$StartedAgent
	[System.Diagnostics.Process]$AgentProcess
	[string]$AgentDataDir

	WidgetProcessController([string]$uiExe, [string]$agentExe, [bool]$skipAgent, [string]$agentDataDir) {
		$this.UiExe = $uiExe
		$this.AgentExe = $agentExe
		$this.SkipAgent = $skipAgent
		$this.AgentDataDir = $agentDataDir
		$this.StartedAgent = $false
	}

	[void] EnsureAgent() {
		if ($this.SkipAgent) { return }
		$existing = Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue
		if ($existing) {
			[Logger]::Logger.Log("an uplink-agent is already running (PID $($existing[0].Id)) - leaving it alone", "DarkGray")
			return
		}
		New-Item -ItemType Directory -Force -Path $this.AgentDataDir | Out-Null
		[Logger]::Logger.Log("starting scratch agent: $($this.AgentExe) console --data-dir $($this.AgentDataDir)", "DarkGray")
		$this.AgentProcess = Start-Process -FilePath $this.AgentExe `
			-ArgumentList @("console", "--data-dir", $this.AgentDataDir) `
			-WindowStyle Hidden -PassThru
		$this.StartedAgent = $true
		Start-Sleep -Seconds 3
	}

	[void] StopAgent() {
		if (-not $this.StartedAgent -or -not $this.AgentProcess) { return }
		Stop-Process -Id $this.AgentProcess.Id -Force -ErrorAction SilentlyContinue
		$this.AgentProcess.WaitForExit(5000) | Out-Null
	}

	[void] StopUi() {
		$targets = @(Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue)
		$idFilter = [UiProcessSampler]::Identifier
		$webviews = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
			Where-Object { $_.CommandLine -like "*$idFilter*" })
		foreach ($p in $targets) {
			Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
		}
		foreach ($p in $webviews) {
			Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
		}
		if ($targets.Count -gt 0 -or $webviews.Count -gt 0) {
			Start-Sleep -Seconds 2
		}
	}

	[void] StartUi() {
		Start-Process -FilePath $this.UiExe | Out-Null
	}
}

# One (cpu%, rssMb) reading for one N, plus the N=0 baseline it was measured
# against - kept together so the delta-per-widget math has both numbers at
# hand without re-deriving which entry is the baseline.
class WidgetBudgetReport {
	[string]$RepoRoot
	[hashtable]$Machine
	[string]$Kind
	[string]$Mode
	[System.Collections.Generic.List[psobject]]$PerCount

	WidgetBudgetReport([string]$repoRoot, [hashtable]$machine, [string]$kind, [string]$mode) {
		$this.RepoRoot = $repoRoot
		$this.Machine = $machine
		$this.Kind = $kind
		$this.Mode = $mode
		$this.PerCount = New-Object System.Collections.Generic.List[psobject]
	}

	static [double] Median([double[]]$values) {
		if ($values.Count -eq 0) { return 0 }
		$sorted = $values | Sort-Object
		$mid = [math]::Floor($sorted.Count / 2)
		if ($sorted.Count % 2 -eq 1) { return $sorted[$mid] }
		return ($sorted[$mid - 1] + $sorted[$mid]) / 2
	}

	[void] AddCount([int]$count, [System.Collections.Generic.List[psobject]]$results) {
		$cpu = [WidgetBudgetReport]::Median([double[]]($results | ForEach-Object { $_.cpuPercentOfOneCore }))
		$rss = [WidgetBudgetReport]::Median([double[]]($results | ForEach-Object { $_.peakTotalRssMb }))
		$this.PerCount.Add([pscustomobject]@{
				count    = $count
				cpuMedian = $cpu
				rssMedian = $rss
				results  = $results
			})
	}

	[psobject] Baseline() {
		return $this.PerCount | Where-Object { $_.count -eq 0 } | Select-Object -First 1
	}

	[void] PrintAndBudgetCheck() {
		$baseline = $this.Baseline()
		[Logger]::Logger.LogDisplay("Results - kind=$($this.Kind) mode=$($this.Mode)", "Cyan")
		if (-not $baseline) {
			[Logger]::Logger.Log("no N=0 baseline was measured - cannot compute a per-widget delta", "Yellow")
			return
		}
		[Logger]::Logger.Log("N=0 baseline: $($baseline.cpuMedian)% of one core, $($baseline.rssMedian) MB peak RSS", "DarkGray")
		foreach ($entry in ($this.PerCount | Where-Object { $_.count -gt 0 } | Sort-Object count)) {
			$cpuPerWidget = [math]::Round(($entry.cpuMedian - $baseline.cpuMedian) / $entry.count, 3)
			$rssPerWidget = [math]::Round(($entry.rssMedian - $baseline.rssMedian) / $entry.count, 1)
			$cpuPass = if ($cpuPerWidget -le 1) { "PASS" } else { "FAIL" }
			$rssPass = if ($rssPerWidget -le 80) { "PASS" } else { "FAIL" }
			[Logger]::Logger.Log(
				("N={0}: total {1}% CPU / {2} MB -> per-widget {3}% CPU ({4}, budget <=1%), {5} MB RSS ({6}, budget <=80MB)" -f `
						$entry.count, $entry.cpuMedian, $entry.rssMedian, $cpuPerWidget, $cpuPass, $rssPerWidget, $rssPass),
				"Green")
		}
	}

	[string] Save() {
		$outDir = Join-Path $this.RepoRoot "target\perf\results"
		New-Item -ItemType Directory -Force -Path $outDir | Out-Null
		$stamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH-mm-ssZ")
		$path = Join-Path $outDir "widget-perf-$($this.Kind)-$($this.Mode)-$stamp.json"
		@{
			machine  = $this.Machine
			kind     = $this.Kind
			mode     = $this.Mode
			perCount = $this.PerCount
		} | ConvertTo-Json -Depth 10 | Set-Content -Path $path -Encoding UTF8
		return $path
	}
}

# Pre-flight checks for conditions that silently invalidate a run rather
# than failing it: a UI exe that cannot load its frontend (every window is an
# Edge error page, so the widget body is never rendered or measured), and an
# agent the UI will not trust (the widget feed then runs the in-process
# fallback collectors inside uplink-ui, see ui/src-tauri/src/ipc/pillars/
# fallback.rs, which dominates the widget's measured cost).
class WidgetRunPreflight {
	# ui/src-tauri/tauri.conf.json `build.devUrl`.
	static [int]$DevServerPort = 1420
	static [string]$AgentServiceName = "ArcaneUplinkAgent"

	# A `cargo build` of uplink-ui (which `cargo xtask build` is) has no
	# `tauri/custom-protocol` feature, so it loads `devUrl` instead of
	# embedded assets. Embedded builds carry Vite's hashed entry chunk path
	# as an asset key.
	static [bool] HasEmbeddedFrontend([string]$uiExe) {
		try {
			$bytes = [System.IO.File]::ReadAllBytes($uiExe)
			$text = [System.Text.Encoding]::ASCII.GetString($bytes)
			return [regex]::IsMatch($text, "/assets/index-[A-Za-z0-9_-]{6,}\.js")
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	static [bool] DevServerListening() {
		$listener = Get-NetTCPConnection -State Listen -LocalPort ([WidgetRunPreflight]::DevServerPort) -ErrorAction SilentlyContinue
		return $null -ne $listener
	}

	static [bool] IsElevated() {
		$principal = New-Object System.Security.Principal.WindowsPrincipal([System.Security.Principal.WindowsIdentity]::GetCurrent())
		return $principal.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	# Returns "embedded", "dev-server" or $null (no frontend reachable).
	static [string] FrontendSource([string]$uiExe) {
		if ([WidgetRunPreflight]::HasEmbeddedFrontend($uiExe)) { return "embedded" }
		if ([WidgetRunPreflight]::DevServerListening()) { return "dev-server" }
		return $null
	}

	# Release builds only trust a SYSTEM/Administrators-owned agent pipe
	# (ui/src-tauri/src/ipc/mod.rs `server_trust`); debug builds also trust
	# a console agent running as the current user.
	static [string] ExpectedFeedRoute([string]$uiExe, [bool]$skipAgent) {
		$service = Get-Service -Name ([WidgetRunPreflight]::AgentServiceName) -ErrorAction SilentlyContinue
		if ($service -and $service.Status -eq "Running") { return "agent" }
		if ($uiExe -match "\\debug\\") { return "agent" }
		if (-not $skipAgent -and [WidgetRunPreflight]::IsElevated()) { return "agent" }
		return "fallback"
	}
}

#endregion Classes

#region Native window hiding
#
# Plain functions, not a class method: Add-Type registers
# ArcaneUplinkPerf.User32 at runtime, and PowerShell classes resolve the
# types their method bodies reference ahead of time (see PerfCommon.psm1's
# own doc comment on the same constraint) - a class method calling a
# runtime-registered Add-Type type fails the same "Unable to find type" way
# a cross-file class reference does. Plain functions resolve type literals
# when they run, not when the script is parsed, so this works.

function Register-ArcaneUplinkPerfNative {
	if (-not ("ArcaneUplinkPerf.TopLevelWindows" -as [type])) {
		Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace ArcaneUplinkPerf {
	public class TopLevelWindow {
		public IntPtr Handle;
		public string Title;
		public bool Visible;
	}

	public static class TopLevelWindows {
		private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
		[DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
		[DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
		[DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hWnd);
		[DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr hWnd, uint cmd);
		[DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int max);
		[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

		// Unowned, titled top-level windows of one process (GW_OWNER = 4).
		public static List<TopLevelWindow> ForProcess(uint processId) {
			var found = new List<TopLevelWindow>();
			EnumWindows((hWnd, lParam) => {
				uint owner;
				GetWindowThreadProcessId(hWnd, out owner);
				if (owner != processId || GetWindow(hWnd, 4) != IntPtr.Zero) return true;
				var title = new StringBuilder(256);
				GetWindowText(hWnd, title, title.Capacity);
				if (title.Length == 0) return true;
				found.Add(new TopLevelWindow { Handle = hWnd, Title = title.ToString(), Visible = IsWindowVisible(hWnd) });
				return true;
			}, IntPtr.Zero);
			return found;
		}
	}
}
'@
	}
}

# Title of the main window (ui/src-tauri/tauri.conf.json, label "main").
# Widget windows are titled "Arcane Uplink widget" (widgets/host.rs), so the
# match must be exact.
$script:MainWindowTitle = "Arcane Uplink"

# ShowWindow(SW_HIDE) on the host's main window - see the script's own
# .NOTES for why this, not the app's close-to-tray feature, is used to reach
# the "hidden to tray" state this measures. Found by exact title, not by
# Process.MainWindowHandle: that returns the first visible unowned window in
# Z-order, which is a widget window as soon as one is open, so hiding it
# left the main window visible (and a widget hidden) for every N > 0.
function Hide-ArcaneUplinkWindow([int]$ProcessId) {
	Register-ArcaneUplinkPerfNative
	$main = [ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
		Where-Object { $_.Title -ceq $script:MainWindowTitle } |
		Select-Object -First 1
	if (-not $main) { return $false }
	# SW_HIDE = 0
	[ArcaneUplinkPerf.TopLevelWindows]::ShowWindow($main.Handle, 0) | Out-Null
	return $true
}

# Titles and visibility of the host's top-level windows, recorded with each
# result so a run shows which windows were actually on screen.
function Get-ArcaneUplinkWindows([int]$ProcessId) {
	Register-ArcaneUplinkPerfNative
	return @([ArcaneUplinkPerf.TopLevelWindows]::ForProcess([uint32]$ProcessId) |
		Where-Object { $_.Title -like "$($script:MainWindowTitle)*" } |
		ForEach-Object { [pscustomobject]@{ title = $_.Title; visible = $_.Visible } })
}

#endregion Native window hiding

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	[Logger]::Logger.Log("Arcane Uplink - widget performance budget harness", "Cyan")

	if (-not $UiExe) {
		$release = Join-Path $repoRoot "target\release\uplink-ui.exe"
		$debug = Join-Path $repoRoot "target\debug\uplink-ui.exe"
		if (Test-Path $release) { $UiExe = $release }
		elseif (Test-Path $debug) { $UiExe = $debug }
	}
	if (-not $UiExe -or -not (Test-Path $UiExe)) {
		[ScriptControl]::StopOnFailure("uplink-ui not found. Build it first: cargo xtask build (or cargo xtask dev for a debug build)")
	}

	if (-not $SkipAgent -and -not $AgentExe) {
		foreach ($candidate in @("target\dev-agent\uplink-agent.exe", "target\debug\uplink-agent.exe", "target\release\uplink-agent.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { $AgentExe = $full; break }
		}
	}
	if (-not $SkipAgent -and (-not $AgentExe -or -not (Test-Path $AgentExe)) -and -not (Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue)) {
		[ScriptControl]::StopOnFailure("uplink-agent not found and none is running. Build it first (cargo xtask agent, or cargo build -p uplink-agent), or pass -SkipAgent to measure widgets against a disconnected feed")
	}

	$frontendSource = [WidgetRunPreflight]::FrontendSource($UiExe)
	if (-not $frontendSource) {
		[ScriptControl]::StopOnFailure("$UiExe has no embedded frontend and nothing listens on localhost:$([WidgetRunPreflight]::DevServerPort) - every window would be an error page. Build an embedded one: pnpm --dir ui tauri build --no-bundle")
	}
	if ($frontendSource -eq "dev-server") {
		[Logger]::Logger.Log("frontend comes from the Vite dev server (unminified, StrictMode dev build) - not representative of a release build", "Yellow")
	}
	$feedRoute = [WidgetRunPreflight]::ExpectedFeedRoute($UiExe, [bool]$SkipAgent)
	if ($feedRoute -eq "fallback") {
		[Logger]::Logger.Log("a release UI only trusts a SYSTEM/Administrators agent: with no running $([WidgetRunPreflight]::AgentServiceName) service and a non-elevated shell, the widget feed runs the in-process fallback collectors inside uplink-ui (host CPU/RSS). Run elevated or install the service to measure the agent route", "Yellow")
	}

	$machine = [MachineState]::Capture()
	$machine.frontendSource = $frontendSource
	$machine.expectedFeedRoute = $feedRoute
	[Logger]::Logger.Log("Machine: $($machine.cpuModel), $($machine.logicalCores) logical cores", "DarkGray")
	[Logger]::Logger.Log("kind=$Kind mode=$Mode counts=$($Counts -join ',') UiExe=$UiExe", "DarkGray")

	$identifier = [UiProcessSampler]::Identifier
	$appConfigDir = Join-Path $env:APPDATA $identifier
	$widgetsJsonPath = Join-Path $appConfigDir "widgets.json"
	[Logger]::Logger.Log("widgets config: $widgetsJsonPath", "DarkGray")

	$configWriter = [WidgetConfigWriter]::new($widgetsJsonPath)
	$configWriter.Backup()

	$agentDataDir = Join-Path $repoRoot "target\perf\widget-agent-data"
	$controller = [WidgetProcessController]::new($UiExe, $AgentExe, [bool]$SkipAgent, $agentDataDir)

	$report = [WidgetBudgetReport]::new($repoRoot, $machine, $Kind, $Mode)

	try {
		$controller.EnsureAgent()

		foreach ($count in ($Counts | Sort-Object)) {
			[Logger]::Logger.Log("--- N=$count ---", "Cyan")
			$controller.StopUi()
			$configWriter.WriteWidgets($Kind, $Mode, $count)
			$controller.StartUi()

			$sampler = [UiProcessSampler]::new()
			$discovered = $false
			$deadline = (Get-Date).AddSeconds(30)
			while ((Get-Date) -lt $deadline) {
				if ($sampler.Discover()) { $discovered = $true; break }
				Start-Sleep -Milliseconds 500
			}
			if (-not $discovered) {
				[ScriptControl]::StopOnFailure("uplink-ui did not appear within 30s after launch (N=$count)")
			}

			$hidden = $false
			$hideDeadline = (Get-Date).AddSeconds(15)
			while (-not $hidden -and (Get-Date) -lt $hideDeadline) {
				$hidden = Hide-ArcaneUplinkWindow $sampler.HostProcessId
				if (-not $hidden) { Start-Sleep -Milliseconds 500 }
			}
			if (-not $hidden) {
				[Logger]::Logger.Log("could not find the main window to hide within 15s - measuring with it as-is", "Yellow")
			}

			Start-Sleep -Seconds $SettleSeconds

			$results = New-Object System.Collections.Generic.List[psobject]
			for ($i = 1; $i -le $Repeats; $i++) {
				[Logger]::Logger.Log("N=$count window $i/$Repeats (${WindowSeconds}s)", "DarkGray")
				$breakdownStart = [ProcessBreakdown]::Capture($sampler.HostProcessId, $identifier)
				$result = $sampler.SampleWindow($WindowSeconds)
				if ($null -eq $result) {
					[ScriptControl]::StopOnFailure("sampling window $i failed for N=$count (did the app exit?)")
				}
				$breakdownEnd = [ProcessBreakdown]::Capture($sampler.HostProcessId, $identifier)
				$processes = [ProcessBreakdown]::Diff($breakdownStart, $breakdownEnd, $result.wallSeconds)
				$result | Add-Member -NotePropertyName processes -NotePropertyValue $processes
				$result | Add-Member -NotePropertyName windows -NotePropertyValue (Get-ArcaneUplinkWindows $sampler.HostProcessId)
				foreach ($row in $processes) {
					[Logger]::Logger.Log(("  {0,-40} pid {1,-6} {2,6}% CPU {3,7} MB RSS {4,7} MB private" -f $row.role, $row.pid, $row.cpuPercentOfOneCore, $row.rssMb, $row.privateMb), "DarkGray")
				}
				foreach ($window in $result.windows) {
					[Logger]::Logger.Log(("  window '{0}' visible={1}" -f $window.title, $window.visible), "DarkGray")
				}
				$results.Add($result)
				[Logger]::Logger.Log(("N={0} window {1}: {2}% of one core, total RSS peak {3} MB, {4} webview process(es)" -f `
							$count, $i, $result.cpuPercentOfOneCore, $result.peakTotalRssMb, $result.webviewProcessCount), "Green")
			}
			$report.AddCount($count, $results)
		}
	}
	finally {
		$controller.StopUi()
		$controller.StopAgent()
	}

	$report.PrintAndBudgetCheck()
	$jsonPath = $report.Save()
	[Logger]::Logger.Log("JSON written to $jsonPath", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
	Exit 1
}
finally {
	if ($configWriter) { $configWriter.Restore() }
}

#endregion Script Execution
