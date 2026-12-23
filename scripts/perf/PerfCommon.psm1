<#
.SYNOPSIS
	Shared classes for the `scripts/perf/Measure-*.ps1` harnesses that sample
	a running Arcane Uplink UI process.

.DESCRIPTION
	A `.psm1` module, not a dot-sourced `.ps1`, because PowerShell classes are
	compiled ahead of time: a class method body that references another
	class (e.g. `UiProcessSampler.SampleWindow` calling `[MachineState]::...`)
	needs that type to already be known when the *importing* script itself is
	parsed, not merely executed - plain dot-sourcing runs too late for that
	and fails with "Unable to find type" at parse time. Importing via `using
	module` (which must be the first statement in the importing script) loads
	the module's types before the rest of that script is compiled:

		using module '.\PerfCommon.psm1'

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/PerfCommon.psm1
#>

class Logger {
	static [Logger]$Logger = [Logger]::new()

	[void] Log([string]$message, [string]$color) {
		Write-Host $message -ForegroundColor $color
	}

	[void] LogDisplay([string]$message, [string]$color) {
		Write-Host ""
		Write-Host $message -ForegroundColor $color
	}
}

class ScriptControl {
	static [void] StopExecution([datetime]$startTime) {
		$elapsed = [math]::Round(((Get-Date) - $startTime).TotalSeconds, 1)
		[Logger]::Logger.LogDisplay("Completed in ${elapsed}s", "Green")
		Exit 0
	}

	static [void] StopOnFailure([string]$message) {
		[Logger]::Logger.LogDisplay("FAILURE: $message", "Red")
		Exit 1
	}
}

class MachineState {
	static [hashtable] Capture() {
		$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
		$os = Get-CimInstance Win32_OperatingSystem
		$gpu = Get-CimInstance Win32_VideoController | Select-Object -First 1
		return @{
			hostname      = $env:COMPUTERNAME
			os            = $os.Caption + " " + $os.Version
			cpuModel      = $cpu.Name.Trim()
			logicalCores  = $cpu.NumberOfLogicalProcessors
			gpu           = $gpu.Name
			displayMode   = "$($gpu.CurrentHorizontalResolution)x$($gpu.CurrentVerticalResolution)"
			capturedAtIso = (Get-Date).ToUniversalTime().ToString("o")
		}
	}

	static [array] TopProcesses([int]$count) {
		return Get-Process |
			Sort-Object CPU -Descending |
			Select-Object -First $count |
			ForEach-Object { @{ name = $_.ProcessName; cpuSeconds = [math]::Round($_.CPU, 1) } }
	}
}

# Builds the human-readable cause behind UiProcessSampler.SampleWindow
# returning $null, so a failed window says whether the host exited or sampling
# itself threw. Pure function of what the caller already observed, so it is
# unit-testable without a live process - see
# scripts/perf/tests/PerfCommon.Tests.ps1. Unknown is reported as unknown,
# never guessed and never reported as a number - so `$exitCodeKnown = $false`
# always renders as the word "unknown", never a 0 or any other invented exit
# code.
class SampleFailureClassifier {
	static [string] Describe(
		[bool]$hostExited,
		[int]$hostProcessId,
		[bool]$exitCodeKnown,
		[System.Nullable[int]]$exitCode,
		[string]$exceptionMessage
	) {
		if ($exceptionMessage) {
			return "sampling threw for a reason other than the host process exiting (PID $hostProcessId still running) - $exceptionMessage"
		}
		if ($hostExited) {
			$exitText = if ($exitCodeKnown) { "exit code $exitCode" } else { "exit code unknown (no owned process handle, or it could not be read - never guessed)" }
			return "uplink-ui (PID $hostProcessId) exited during the sampling window - $exitText"
		}
		return "SampleWindow returned `$null without recording why (host PID $hostProcessId still running, no exception caught) - this is a bug in SampleWindow's own classification, please report it"
	}
}

# Samples the CPU, working set and private bytes of the one `uplink-ui`
# process: the iced app hosts the main window and every widget window in a
# single process, so there is no child-process tree to walk.
class UiProcessSampler {
	# Names the per-user config directory (`%APPDATA%\<identifier>`), see
	# crates/uplink-host/src/paths.rs.
	static [string]$Identifier = "dev.arcaneuplink.app"
	static [string[]]$HostNames = @("uplink-ui")

	[int]$HostProcessId
	# The live Process handle the caller launched. A .NET Process instance can
	# still be queried for .HasExited/.ExitCode after the process exits as
	# long as that same object was never re-fetched (Get-Process again after
	# exit would just fail to find it).
	[System.Diagnostics.Process]$HostProcess
	# Set by SampleWindow just before it returns $null; $null again at the
	# start of every SampleWindow call and whenever a call succeeds - never
	# stale from a previous failed window.
	[psobject]$LastFailure

	# Binds to a process the caller itself launched (`Start-Process
	# -PassThru`) rather than searching the machine by name, which could pick
	# a developer's own running app or another agent's launch. Returns $false,
	# without throwing, the instant the process is confirmed not running - a
	# launch failure or an immediate single-instance exit (a second launch
	# hands off to the running instance and exits) is not distinguished here.
	[bool] BindToProcess([System.Diagnostics.Process]$launchedProcess) {
		try {
			if (-not $launchedProcess) { return $false }
			$launchedProcess.Refresh()
			if ($launchedProcess.HasExited) { return $false }
			$this.HostProcess = $launchedProcess
			$this.HostProcessId = $launchedProcess.Id
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	# Builds the $LastFailure descriptor for "the host process is gone" -
	# tries to read a real exit code from the owned Process handle, reporting
	# "unknown" (never a guessed number) when none is available or reading it
	# fails.
	static [psobject] ClassifyHostExit([System.Diagnostics.Process]$hostProcess, [int]$hostProcessId) {
		$exitCodeKnown = $false
		$exitCode = $null
		if ($hostProcess) {
			try {
				$hostProcess.Refresh()
				if ($hostProcess.HasExited) {
					$exitCode = $hostProcess.ExitCode
					$exitCodeKnown = $true
				}
			}
			catch {
				# Handle could not be queried - exitCodeKnown stays $false;
				# never guess a number here.
			}
		}
		return [pscustomobject]@{
			hostExited       = $true
			exitCodeKnown    = $exitCodeKnown
			exitCode         = $exitCode
			exceptionMessage = $null
			message          = [SampleFailureClassifier]::Describe($true, $hostProcessId, $exitCodeKnown, $exitCode, $null)
		}
	}

	[psobject] SampleWindow([int]$seconds) {
		$this.LastFailure = $null
		try {
			$first = Get-Process -Id $this.HostProcessId -ErrorAction SilentlyContinue
			if (-not $first) {
				$this.LastFailure = [UiProcessSampler]::ClassifyHostExit($this.HostProcess, $this.HostProcessId)
				return $null
			}
			$cpuStart = $first.CPU
			$wallStart = Get-Date

			$rssSamples = New-Object System.Collections.Generic.List[double]
			$privateSamples = New-Object System.Collections.Generic.List[double]
			$cpuEnd = $cpuStart

			for ($t = 0; $t -lt $seconds; $t++) {
				Start-Sleep -Seconds 1
				$proc = Get-Process -Id $this.HostProcessId -ErrorAction SilentlyContinue
				if (-not $proc) {
					$this.LastFailure = [UiProcessSampler]::ClassifyHostExit($this.HostProcess, $this.HostProcessId)
					return $null
				}
				$rssSamples.Add($proc.WorkingSet64 / 1MB)
				$privateSamples.Add($proc.PrivateMemorySize64 / 1MB)
				$cpuEnd = $proc.CPU
			}

			$wallSeconds = ((Get-Date) - $wallStart).TotalSeconds
			$cpuSeconds = $cpuEnd - $cpuStart
			$logicalCores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors

			return [pscustomobject]@{
				wallSeconds         = [math]::Round($wallSeconds, 2)
				cpuSeconds          = [math]::Round($cpuSeconds, 3)
				cpuPercentOfOneCore = [math]::Round(($cpuSeconds / $wallSeconds) * 100, 2)
				cpuPercentOfMachine = [math]::Round((($cpuSeconds / $wallSeconds) * 100) / $logicalCores, 3)
				peakRssMb           = [math]::Round(($rssSamples | Measure-Object -Maximum).Maximum, 1)
				meanRssMb           = [math]::Round(($rssSamples | Measure-Object -Average).Average, 1)
				privateMb           = [math]::Round($privateSamples[$privateSamples.Count - 1], 1)
				peakPrivateMb       = [math]::Round(($privateSamples | Measure-Object -Maximum).Maximum, 1)
				topProcesses        = [MachineState]::TopProcesses(5)
			}
		}
		catch {
			$this.LastFailure = [pscustomobject]@{
				hostExited       = $false
				exitCodeKnown    = $false
				exitCode         = $null
				exceptionMessage = $PSItem.ToString()
				message          = [SampleFailureClassifier]::Describe($false, $this.HostProcessId, $false, $null, $PSItem.ToString())
			}
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
	}
}

# Backs up one config file before the harness rewrites it and restores it
# byte-identically afterwards (removing it again when none existed). The
# SHA-256 before and after is exposed so a run can report that the operator's
# file really came back unchanged.
class ConfigFileGuard {
	[string]$Path
	[string]$BackupPath
	[bool]$HadOriginal
	[string]$HashBefore

	ConfigFileGuard([string]$path) {
		$this.Path = $path
		$this.BackupPath = "$path.perf-backup"
	}

	static [string] Hash([string]$path) {
		if (-not (Test-Path $path)) { return "absent" }
		return (Get-FileHash -Path $path -Algorithm SHA256).Hash
	}

	[void] Backup() {
		$this.HadOriginal = Test-Path $this.Path
		$this.HashBefore = [ConfigFileGuard]::Hash($this.Path)
		if ($this.HadOriginal) {
			Copy-Item -Path $this.Path -Destination $this.BackupPath -Force
		}
	}

	# No BOM: serde_json does not skip a leading byte-order mark, so a BOM'd
	# file would be moved aside as corrupt.
	[void] WriteText([string]$text) {
		New-Item -ItemType Directory -Force -Path (Split-Path -Parent $this.Path) | Out-Null
		[System.IO.File]::WriteAllText($this.Path, $text, (New-Object System.Text.UTF8Encoding($false)))
	}

	[void] Restore() {
		if ($this.HadOriginal) {
			if (Test-Path $this.BackupPath) {
				Copy-Item -Path $this.BackupPath -Destination $this.Path -Force
			}
		}
		elseif (Test-Path $this.Path) {
			Remove-Item -Path $this.Path -Force -ErrorAction SilentlyContinue
		}
		if (Test-Path $this.BackupPath) {
			Remove-Item -Path $this.BackupPath -Force -ErrorAction SilentlyContinue
		}
	}

	[bool] MatchesOriginal() {
		return [ConfigFileGuard]::Hash($this.Path) -eq $this.HashBefore
	}
}

# The three user files a UI measurement rewrites: ui.json (theme and motion),
# tray.json (close-to-tray, so the main window can be hidden) and widgets.json
# (emptied, so no widget window is part of the measured state).
class UiRunConfig {
	[string]$Directory
	[ConfigFileGuard]$Ui
	[ConfigFileGuard]$Tray
	[ConfigFileGuard]$Widgets

	UiRunConfig() {
		$this.Directory = Join-Path $env:APPDATA ([UiProcessSampler]::Identifier)
		$this.Ui = [ConfigFileGuard]::new((Join-Path $this.Directory "ui.json"))
		$this.Tray = [ConfigFileGuard]::new((Join-Path $this.Directory "tray.json"))
		$this.Widgets = [ConfigFileGuard]::new((Join-Path $this.Directory "widgets.json"))
	}

	[void] BackupAll() {
		$this.Ui.Backup()
		$this.Tray.Backup()
		$this.Widgets.Backup()
	}

	[void] RestoreAll() {
		$this.Ui.Restore()
		$this.Tray.Restore()
		$this.Widgets.Restore()
	}

	[bool] AllMatchOriginal() {
		return $this.Ui.MatchesOriginal() -and $this.Tray.MatchesOriginal() -and $this.Widgets.MatchesOriginal()
	}

	[hashtable] Hashes() {
		return @{
			uiJsonBefore      = $this.Ui.HashBefore
			uiJsonAfter       = [ConfigFileGuard]::Hash($this.Ui.Path)
			trayJsonBefore    = $this.Tray.HashBefore
			trayJsonAfter     = [ConfigFileGuard]::Hash($this.Tray.Path)
			widgetsJsonBefore = $this.Widgets.HashBefore
			widgetsJsonAfter  = [ConfigFileGuard]::Hash($this.Widgets.Path)
		}
	}

	# Sets the theme and motion settings on top of the operator's own ui.json,
	# so every other setting (renderer, tier, units) stays as configured.
	static [string] PatchUiJson([string]$existingJson, [string]$themeId, [string]$reducedMotion) {
		$settings = if ($existingJson) { $existingJson | ConvertFrom-Json } else { [pscustomobject]@{ version = 1 } }
		foreach ($pair in @(@("theme_id", $themeId), @("reduced_motion", $reducedMotion))) {
			if ($settings.PSObject.Properties[$pair[0]]) { $settings.($pair[0]) = $pair[1] }
			else { $settings | Add-Member -NotePropertyName $pair[0] -NotePropertyValue $pair[1] }
		}
		return ($settings | ConvertTo-Json -Depth 8)
	}

	# Sets sidebar_collapsed on a ui.json text, keeping every other setting.
	static [string] WithSidebarCollapsed([string]$existingJson, [bool]$collapsed) {
		$settings = if ($existingJson) { $existingJson | ConvertFrom-Json } else { [pscustomobject]@{ version = 1 } }
		if ($settings.PSObject.Properties["sidebar_collapsed"]) { $settings.sidebar_collapsed = $collapsed }
		else { $settings | Add-Member -NotePropertyName "sidebar_collapsed" -NotePropertyValue $collapsed }
		return ($settings | ConvertTo-Json -Depth 8)
	}

	# Applies on top of Apply, so the theme and motion seeds are kept.
	[void] ApplySidebarCollapsed([bool]$collapsed) {
		$existing = if (Test-Path $this.Ui.Path) { Get-Content -Path $this.Ui.Path -Raw } else { $null }
		$this.Ui.WriteText([UiRunConfig]::WithSidebarCollapsed($existing, $collapsed))
	}

	static [string] TrayJson([bool]$closeToTray) {
		return ([ordered]@{
				version            = 1
				closeToTrayEnabled = $closeToTray
				hiddenAtUpdateExit = $false
			} | ConvertTo-Json)
	}

	static [string] EmptyWidgetsJson() {
		return ([ordered]@{
				version                = 1
				keepOpenWhenMainClosed = $true
				widgets                = @()
			} | ConvertTo-Json)
	}

	[void] Apply([string]$themeId, [string]$reducedMotion, [bool]$closeToTray) {
		$existing = if (Test-Path $this.Ui.Path) { Get-Content -Path $this.Ui.Path -Raw } else { $null }
		$this.Ui.WriteText([UiRunConfig]::PatchUiJson($existing, $themeId, $reducedMotion))
		$this.Tray.WriteText([UiRunConfig]::TrayJson($closeToTray))
		$this.Widgets.WriteText([UiRunConfig]::EmptyWidgetsJson())
	}
}

# Win32 window enumeration for the one `uplink-ui` process. Registered at module
# load; class methods reach it through a runtime type lookup because classes
# resolve type literals when the module is parsed, before Add-Type has run.
if (-not ("ArcaneUplinkUi.Win" -as [type])) {
	Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace ArcaneUplinkUi {
	public class TopLevel {
		public IntPtr Handle;
		public string Title;
		public bool Visible;
	}

	public static class Win {
		private delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
		[DllImport("user32.dll")] private static extern bool EnumWindows(EnumWindowsProc callback, IntPtr lParam);
		[DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
		[DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hWnd);
		[DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr hWnd, uint cmd);
		[DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int max);
		[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
		[DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);

		// Unowned, titled top-level windows of one process (GW_OWNER = 4).
		public static List<TopLevel> ForProcess(uint processId) {
			var found = new List<TopLevel>();
			EnumWindows((hWnd, lParam) => {
				uint owner;
				GetWindowThreadProcessId(hWnd, out owner);
				if (owner != processId || GetWindow(hWnd, 4) != IntPtr.Zero) return true;
				var title = new StringBuilder(256);
				GetWindowText(hWnd, title, title.Capacity);
				if (title.Length == 0) return true;
				found.Add(new TopLevel { Handle = hWnd, Title = title.ToString(), Visible = IsWindowVisible(hWnd) });
				return true;
			}, IntPtr.Zero);
			return found;
		}
	}
}
'@
}

class UiWindows {
	# The main window is "Arcane Uplink"; widget windows are "Arcane Uplink widget".
	static [string]$MainTitle = "Arcane Uplink"
	static [uint32]$WmClose = 0x0010

	static [object] FindMain([int]$processId) {
		$win = [type]"ArcaneUplinkUi.Win"
		$title = [UiWindows]::MainTitle
		foreach ($window in $win::ForProcess([uint32]$processId)) {
			if ($window.Title -ceq $title) { return $window }
		}
		return $null
	}

	# Waits for the main window to be visible; $false when it never appears.
	static [bool] WaitMainVisible([int]$processId, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			$main = [UiWindows]::FindMain($processId)
			if ($main -and $main.Visible) { return $true }
			Start-Sleep -Milliseconds 500
		}
		return $false
	}

	# Posts WM_CLOSE so the close guard hides the window to the tray (needs
	# closeToTrayEnabled in tray.json and a tray icon). Returns $null once the
	# window is hidden and still a valid handle after a settle delay, otherwise
	# the reason it was not: DestroyWindow hides a window before destroying it,
	# so a single "not visible" observation is not proof of a hide.
	static [string] HideMainToTray([int]$processId, [int]$timeoutSeconds) {
		$win = [type]"ArcaneUplinkUi.Win"
		$main = [UiWindows]::FindMain($processId)
		if (-not $main) { return "the main window was not found" }
		$win::PostMessage($main.Handle, [UiWindows]::WmClose, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			if (-not (Get-Process -Id $processId -ErrorAction SilentlyContinue)) {
				return "uplink-ui exited after WM_CLOSE instead of hiding - no tray icon on this machine, or tray.json was not read"
			}
			$now = [UiWindows]::FindMain($processId)
			if ($now -and -not $now.Visible) {
				Start-Sleep -Milliseconds 750
				$again = [UiWindows]::FindMain($processId)
				$alive = [bool](Get-Process -Id $processId -ErrorAction SilentlyContinue)
				if ($alive -and $again -and -not $again.Visible -and $again.Handle -eq $now.Handle -and $win::IsWindow($again.Handle)) {
					return $null
				}
				if (-not $alive) { return "uplink-ui exited while confirming the hide - it quit instead of hiding to the tray" }
			}
			Start-Sleep -Milliseconds 300
		}
		return "the main window did not hide within ${timeoutSeconds}s"
	}
}

# Launches and stops the one `uplink-ui` process a harness measures. The app is
# single-instance, so a second launch hands off to a running one and exits.
class UiLauncher {
	# Returns the reason a measurement cannot start, or $null.
	static [string] Preflight() {
		$running = @(Get-Process -Name "uplink-ui" -ErrorAction SilentlyContinue)
		if ($running.Count -gt 0) {
			return "uplink-ui is already running (PID $($running[0].Id)); close it first - a second launch would hand off to it and measure nothing"
		}
		return $null
	}

	# Route ids the app's `--route` parser accepts (route_name in
	# crates/uplink-app/src/shell/startup.rs).
	static [string[]] $RouteIds = @("overview", "resources", "software", "network", "network/map", "resources/memory", "reachability", "alerts", "events", "widgets", "settings", "about")

	static [string[]] RouteArguments([string]$route) {
		if ([UiLauncher]::RouteIds -notcontains $route) {
			throw "unknown route '$route'; expected one of: $([UiLauncher]::RouteIds -join ', ')"
		}
		return @("--route", $route)
	}

	static [string] ResolveExe([string]$repoRoot, [string]$override) {
		if ($override) { return $override }
		foreach ($candidate in @("target\release\uplink-ui.exe", "target\debug\uplink-ui.exe")) {
			$full = Join-Path $repoRoot $candidate
			if (Test-Path $full) { return $full }
		}
		return $null
	}

	# Environment variables are set for the child only: applied before the
	# launch and put back right after.
	static [System.Diagnostics.Process] Launch([string]$exe, [string[]]$arguments, [hashtable]$environment) {
		$previous = @{}
		foreach ($key in $environment.Keys) {
			$previous[$key] = [Environment]::GetEnvironmentVariable($key)
			[Environment]::SetEnvironmentVariable($key, [string]$environment[$key])
		}
		try {
			if ($arguments -and $arguments.Count -gt 0) {
				return Start-Process -FilePath $exe -ArgumentList $arguments -PassThru
			}
			return Start-Process -FilePath $exe -PassThru
		}
		finally {
			foreach ($key in $environment.Keys) {
				[Environment]::SetEnvironmentVariable($key, $previous[$key])
			}
		}
	}

	# The newest `renderer:` line of uplink-ui.log (setting, backend, adapter),
	# recorded with every number because software and GPU rendering differ by
	# an order of magnitude; "unknown" when the log has none.
	static [string] RendererLine() {
		$log = Join-Path $env:LOCALAPPDATA "ArcaneUplink\logs\uplink-ui.log"
		if (-not (Test-Path $log)) { return "unknown" }
		$line = Select-String -Path $log -Pattern "renderer: setting=" | Select-Object -Last 1
		if (-not $line) { return "unknown" }
		return ($line.Line -replace "^\S+\s+", "")
	}

	static [void] Stop([System.Diagnostics.Process]$process) {
		if (-not $process) { return }
		Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
		$process.WaitForExit(5000) | Out-Null
	}
}

# Which agent the UI can reach. A release UI only accepts a privileged agent
# (the installed service, or `console --privileged` from an elevated shell), so
# a plain console agent does not count.
class AgentAvailability {
	static [string]$ServiceName = "ArcaneUplinkAgent"

	static [string] Describe() {
		$service = Get-Service -Name ([AgentAvailability]::ServiceName) -ErrorAction SilentlyContinue
		if ($service -and $service.Status -eq "Running") { return "service" }
		if (Get-Process -Name "uplink-agent" -ErrorAction SilentlyContinue) { return "console-process" }
		return "none"
	}
}

# Verdicts for the UI rows of docs/performance/budget-verification.md.
class UiBudget {
	static [double]$VisibleCpuPercent = 15.0
	static [double]$VisibleRssMb = 400.0
	static [double]$HiddenCpuPercent = 1.0

	# $measured is $null when the state could not be measured: reported as
	# NOT MEASURED, never as a pass.
	static [string] Verdict([object]$measured, [double]$budget) {
		if ($null -eq $measured) { return "NOT MEASURED" }
		if ([double]$measured -le $budget) { return "PASS" }
		return "FAIL"
	}

	# $visible and $hidden are UiProcessSampler.SampleWindow-shaped results
	# (cpuPercentOfOneCore, peakRssMb) or $null.
	static [array] Rows([object]$visible, [object]$hidden) {
		$visibleCpu = if ($visible) { $visible.cpuPercentOfOneCore } else { $null }
		$visibleRss = if ($visible) { $visible.peakRssMb } else { $null }
		$hiddenCpu = if ($hidden) { $hidden.cpuPercentOfOneCore } else { $null }
		return @(
			[pscustomobject]@{ metric = "UI visible dashboard CPU (% of one core)"; budget = [UiBudget]::VisibleCpuPercent; measured = $visibleCpu; verdict = [UiBudget]::Verdict($visibleCpu, [UiBudget]::VisibleCpuPercent) },
			[pscustomobject]@{ metric = "UI visible dashboard RSS (peak working set, MB)"; budget = [UiBudget]::VisibleRssMb; measured = $visibleRss; verdict = [UiBudget]::Verdict($visibleRss, [UiBudget]::VisibleRssMb) },
			[pscustomobject]@{ metric = "UI hidden / tray CPU (% of one core)"; budget = [UiBudget]::HiddenCpuPercent; measured = $hiddenCpu; verdict = [UiBudget]::Verdict($hiddenCpu, [UiBudget]::HiddenCpuPercent) }
		)
	}
}

# Reads the JSON written by the app's frame probe (UPLINK_FRAME_PROBE,
# crates/uplink-app/src/platform/frame_probe.rs) and compares two runs.
class FramePacingSummary {
	static [string[]]$RequiredFields = @("elapsedSeconds", "measuredSeconds", "frames", "intervalsSampled", "p50Ms", "p95Ms", "p99Ms", "maxMs", "missedFrames")

	# Throws when the text is not JSON or lacks a field the harness reads.
	static [psobject] Parse([string]$json) {
		$summary = $json | ConvertFrom-Json
		foreach ($field in [FramePacingSummary]::RequiredFields) {
			if (-not $summary.PSObject.Properties[$field]) {
				throw "frame probe summary has no '$field' field"
			}
		}
		$missedPercent = if ($summary.intervalsSampled -gt 0) { [math]::Round(100.0 * $summary.missedFrames / $summary.intervalsSampled, 2) } else { 0.0 }
		$summary | Add-Member -NotePropertyName missedPercent -NotePropertyValue $missedPercent -Force
		return $summary
	}

	# Reads the probe file once it covers $minMeasuredSeconds; $null on timeout.
	static [psobject] WaitFor([string]$path, [double]$minMeasuredSeconds, [int]$timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			$summary = [FramePacingSummary]::TryRead($path, $minMeasuredSeconds)
			if ($summary) { return $summary }
			Start-Sleep -Seconds 1
		}
		return $null
	}

	# One non-blocking read: $null while the file is absent, mid-write or short.
	static [psobject] TryRead([string]$path, [double]$minMeasuredSeconds) {
		if (-not (Test-Path $path)) { return $null }
		try {
			$summary = [FramePacingSummary]::Parse((Get-Content -Path $path -Raw))
			if ($summary.measuredSeconds -ge $minMeasuredSeconds) { return $summary }
		}
		catch {
			# A write in progress or an older file: the caller polls again.
		}
		return $null
	}

	# loaded - baseline for each pacing figure.
	static [psobject] Delta([psobject]$baseline, [psobject]$loaded) {
		return [pscustomobject]@{
			p50Ms         = [math]::Round($loaded.p50Ms - $baseline.p50Ms, 3)
			p95Ms         = [math]::Round($loaded.p95Ms - $baseline.p95Ms, 3)
			p99Ms         = [math]::Round($loaded.p99Ms - $baseline.p99Ms, 3)
			maxMs         = [math]::Round($loaded.maxMs - $baseline.maxMs, 3)
			missedPercent = [math]::Round($loaded.missedPercent - $baseline.missedPercent, 2)
		}
	}
}
