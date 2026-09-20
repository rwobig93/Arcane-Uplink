<#
.SYNOPSIS
	Shared classes for the `scripts/perf/Measure-*.ps1` harnesses that sample
	a running Arcane Uplink UI process tree.

.DESCRIPTION
	Extracted from Measure-UiPerf.ps1 (item 4-4) so Measure-WidgetPerf.ps1
	(item 6-17) can reuse the same process discovery, sampling and machine-state
	logic instead of duplicating it.

	A `.psm1` module, not a dot-sourced `.ps1`, because PowerShell classes are
	compiled ahead of time: a class method body that references another
	class (e.g. `UiProcessSampler.SampleWindow` calling `[MachineState]::...`)
	needs that type to already be known when the *importing* script itself is
	parsed, not merely executed - plain dot-sourcing runs too late for that
	and fails with "Unable to find type" at parse time. Importing via `using
	module` (which must be the first statement in the importing script) loads
	the module's types before the rest of that script is compiled:

		using module '.\PerfCommon.psm1'

	Behaviour is unchanged from the pre-extraction Measure-UiPerf.ps1 - this is
	a pure move, not a rewrite.

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/perf/PerfCommon.psm1 (item 6-17, extracted from item 4-4's
	Measure-UiPerf.ps1)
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

# Per-process CPU/RSS attribution for one UI process tree: the host exe plus
# each msedgewebview2.exe child, labelled with its Chromium role from the
# `--type=` command-line argument (none = browser, renderer, gpu-process,
# utility + its `--utility-sub-type=`). Used around a sampling window as two
# snapshots (Capture before, Capture after, then Diff) so it never changes
# how UiProcessSampler.SampleWindow measures the totals.
class ProcessBreakdown {
	static [string] RoleFromCommandLine([string]$commandLine) {
		if (-not $commandLine) { return "unknown" }
		$type = [regex]::Match($commandLine, "--type=([^\s""]+)")
		if (-not $type.Success) { return "browser" }
		$role = $type.Groups[1].Value
		if ($role -eq "utility") {
			$sub = [regex]::Match($commandLine, "--utility-sub-type=([^\s""]+)")
			if ($sub.Success) { return "utility:$($sub.Groups[1].Value)" }
		}
		return $role
	}

	# pid -> @{ pid; name; role; cpuSeconds; rssMb; privateMb } - rssMb is the
	# working set (includes pages shared with other WebView2 processes, so a
	# sum over-counts); privateMb is private bytes, not shared with any.
	static [hashtable] Capture([int]$hostProcessId, [string]$identifier) {
		$snapshot = @{}
		try {
			$hostProc = Get-Process -Id $hostProcessId -ErrorAction SilentlyContinue
			if ($hostProc) {
				$snapshot[$hostProcessId] = @{
					pid        = $hostProcessId
					name       = $hostProc.ProcessName
					role       = "host"
					cpuSeconds = $hostProc.CPU
					rssMb      = $hostProc.WorkingSet64 / 1MB
					privateMb  = $hostProc.PrivateMemorySize64 / 1MB
				}
			}
			$webviews = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
				Where-Object { $_.CommandLine -like "*$identifier*" })
			foreach ($w in $webviews) {
				$p = Get-Process -Id $w.ProcessId -ErrorAction SilentlyContinue
				if (-not $p) { continue }
				$snapshot[[int]$w.ProcessId] = @{
					pid        = [int]$w.ProcessId
					name       = $p.ProcessName
					role       = [ProcessBreakdown]::RoleFromCommandLine($w.CommandLine)
					cpuSeconds = $p.CPU
					rssMb      = $p.WorkingSet64 / 1MB
					privateMb  = $p.PrivateMemorySize64 / 1MB
				}
			}
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
		}
		return $snapshot
	}

	# One row per process seen at the end of the window. CPU is the delta
	# since `start` (a process born mid-window counts from zero); memory is
	# as of the end of the window.
	static [array] Diff([hashtable]$start, [hashtable]$end, [double]$wallSeconds) {
		$rows = @()
		foreach ($processId in $end.Keys) {
			$e = $end[$processId]
			$startCpu = if ($start.ContainsKey($processId)) { $start[$processId].cpuSeconds } else { 0.0 }
			$cpuSeconds = $e.cpuSeconds - $startCpu
			$rows += [pscustomobject]@{
				pid                 = $e.pid
				role                = $e.role
				bornDuringWindow    = -not $start.ContainsKey($processId)
				cpuSeconds          = [math]::Round($cpuSeconds, 3)
				cpuPercentOfOneCore = if ($wallSeconds -gt 0) { [math]::Round(($cpuSeconds / $wallSeconds) * 100, 2) } else { 0 }
				rssMb               = [math]::Round($e.rssMb, 1)
				privateMb           = [math]::Round($e.privateMb, 1)
			}
		}
		$order = @{ "host" = 0; "browser" = 1; "gpu-process" = 2; "renderer" = 3 }
		return @($rows | Sort-Object @{ Expression = { if ($order.ContainsKey($_.role)) { $order[$_.role] } else { 4 } } }, role, pid)
	}
}

# Finds every process reachable from one root PID by following
# ParentProcessId chains at any depth - i.e. true tree descendants, not a
# global process-name or command-line match. Fixes the diagnostic defect
# (2026-09-19 investigation) in UiProcessSampler's old
# `FindWebViewProcessIds`: WebView2's bundle identifier
# (`dev.arcaneuplink.app`) is identical on every launch of this app, so a
# command-line substring match could not tell this run's own WebView2
# subprocesses apart from a leftover instance elsewhere on the machine, or
# another agent's own concurrent launch. A root's own browser process is a
# direct child of the host exe; renderer/gpu-process/utility subprocesses are
# children of the browser process (or of each other via a broker), not of the
# host directly - so this walks the whole reachable tree, not just direct
# children. Pure function of a snapshot the caller captures (an array of
# `@{ pid; parentPid }` - a live `Get-CimInstance Win32_Process` projection,
# or synthetic rows in a test), so it is unit-testable without a live process
# tree - see scripts/perf/tests/PerfCommon.Tests.ps1.
class ProcessTreeWalker {
	# $snapshot: every candidate descendant process (already filtered by the
	# caller to whatever kind it cares about, e.g. msedgewebview2.exe), each
	# row exposing `.pid` and `.parentPid`. A defensive `$visited` set stops a
	# cyclic or self-referential snapshot (which should never occur in a real
	# process tree, but a synthetic/corrupted one must not hang this) from
	# looping forever.
	static [int[]] DescendantPids([array]$snapshot, [int]$rootPid) {
		$byParent = @{}
		foreach ($row in $snapshot) {
			$parentPid = [int]$row.parentPid
			if (-not $byParent.ContainsKey($parentPid)) {
				$byParent[$parentPid] = New-Object System.Collections.Generic.List[object]
			}
			$byParent[$parentPid].Add($row)
		}

		$found = New-Object System.Collections.Generic.List[int]
		$visited = New-Object System.Collections.Generic.HashSet[int]
		$queue = New-Object System.Collections.Generic.Queue[int]
		$queue.Enqueue($rootPid)
		while ($queue.Count -gt 0) {
			$current = $queue.Dequeue()
			if (-not $visited.Add($current)) { continue }
			if (-not $byParent.ContainsKey($current)) { continue }
			foreach ($child in $byParent[$current]) {
				$childPid = [int]$child.pid
				$found.Add($childPid)
				$queue.Enqueue($childPid)
			}
		}
		return @($found | Select-Object -Unique)
	}
}

# Builds the human-readable cause behind UiProcessSampler.SampleWindow
# returning $null - replacing the single "did the app exit?" message that
# previously collapsed every cause into one guess (2026-09-19 diagnostic
# investigation: that guess was wrong at least once - a real run's failure
# was suspected of being a product crash, and was not; the same command
# passed on retry). Pure function of what the caller already observed, so it
# is unit-testable without a live process - see
# scripts/perf/tests/PerfCommon.Tests.ps1. This codebase's rule: unknown is
# reported as unknown, never guessed and never reported as a number - so
# `$exitCodeKnown = $false` always renders as the word "unknown", never a 0
# or any other invented exit code.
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

class UiProcessSampler {
	# Bundle identifier from ui/src-tauri/tauri.conf.json - WebView2 puts it
	# on each subprocess command line. Still used by ProcessBreakdown.Capture
	# (PerfCommon.psm1) for the per-process breakdown/CPU accounting; no
	# longer used here to *discover* this sampler's own WebView2 processes
	# (see FindWebViewProcessIds's own doc comment) - the identifier is
	# identical for every launch of this app, so on its own it cannot tell
	# this run's subprocesses apart from an unrelated one elsewhere.
	static [string]$Identifier = "dev.arcaneuplink.app"
	static [string[]]$HostNames = @("Arcane Uplink", "uplink-ui")

	[int]$HostProcessId
	# The live Process handle for the host, when the caller has one -
	# BindToProcess always sets it (its whole point is binding to a caller-
	# owned launched process); Discover() also keeps the Process object its
	# own by-name search found, since a .NET Process instance can still be
	# queried for .HasExited/.ExitCode after the process exits as long as
	# that same object was never re-fetched (Get-Process again after exit
	# would just fail to find it). $null only if neither has run yet.
	[System.Diagnostics.Process]$HostProcess
	[int[]]$WebViewProcessIds
	# Set by SampleWindow just before it returns $null; $null again at the
	# start of every SampleWindow call and whenever a call succeeds - never
	# stale from a previous failed window.
	[psobject]$LastFailure

	[bool] Discover() {
		try {
			$hostProc = Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue |
				Sort-Object StartTime |
				Select-Object -First 1
			if (-not $hostProc) { return $false }
			$this.HostProcess = $hostProc
			$this.HostProcessId = $hostProc.Id
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	# Binds to a process the caller itself launched (e.g. via
	# `Start-Process -PassThru`) instead of Discover()'s by-name search across
	# the whole machine - the fix for the diagnostic defect this sampler was
	# built around (2026-09-19 investigation): Discover() binds to the
	# *oldest* uplink-ui/Arcane Uplink process found anywhere, which could be
	# a developer's own running app, a leftover from a previous run, or
	# another agent's own launch, not the one this run just started.
	# Measure-WidgetPerf.ps1 (which launches and owns its own uplink-ui
	# process) uses this; Measure-UiPerf.ps1 (which samples an app a human
	# already started and left running - it cannot launch one of its own,
	# see scripts/perf/README.md) keeps using Discover(). Returns $false,
	# without throwing, the instant the process is confirmed not running -
	# a launch failure or an immediate single-instance-plugin exit (see
	# ui/src-tauri/src/lib.rs's tauri_plugin_single_instance: a second
	# launch's process exits almost immediately instead of becoming a host)
	# is not distinguished here; the caller's own retry loop plus
	# [SampleFailureClassifier]/[InstancePrecondition] cover that.
	[bool] BindToProcess([System.Diagnostics.Process]$launchedProcess) {
		try {
			if (-not $launchedProcess) { return $false }
			$launchedProcess.Refresh()
			if ($launchedProcess.HasExited) { return $false }
			$this.HostProcess = $launchedProcess
			$this.HostProcessId = $launchedProcess.Id
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	# Rooted at $this.HostProcessId - see DescendantWebViewProcessIds's own
	# doc comment for why this replaced a global identifier/command-line
	# match.
	[int[]] FindWebViewProcessIds() {
		return [UiProcessSampler]::DescendantWebViewProcessIds($this.HostProcessId)
	}

	# Every msedgewebview2.exe process that is a real tree descendant of
	# $rootPid (see [ProcessTreeWalker]::DescendantPids for the pure logic
	# this wraps), not every WebView2 process on the machine whose command
	# line happens to contain this app's bundle identifier. Static so
	# [WidgetProcessController]::StopUi (Measure-WidgetPerf.ps1) can reuse
	# the exact same scoping when it stops the WebView2 children of the one
	# process it itself started, without needing a live [UiProcessSampler]
	# instance.
	static [int[]] DescendantWebViewProcessIds([int]$rootPid) {
		$snapshot = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
			ForEach-Object { [pscustomobject]@{ pid = [int]$_.ProcessId; parentPid = [int]$_.ParentProcessId } })
		return [ProcessTreeWalker]::DescendantPids($snapshot, $rootPid)
	}

	# Builds the $LastFailure descriptor for "the host process is gone" -
	# tries to read a real exit code from an owned Process handle, reporting
	# "unknown" (never a guessed number) when none is available or reading it
	# fails. See [UiProcessSampler]::HostProcess's own doc comment for when an
	# owned handle exists.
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

	[double] TotalCpuSeconds() {
		$total = 0.0
		$all = @($this.HostProcessId) + $this.WebViewProcessIds
		foreach ($processId in $all) {
			$p = Get-Process -Id $processId -ErrorAction SilentlyContinue
			if ($p) { $total += $p.CPU }
		}
		return $total
	}

	[double] TotalRssMb() {
		$total = 0.0
		$all = @($this.HostProcessId) + $this.WebViewProcessIds
		foreach ($processId in $all) {
			$p = Get-Process -Id $processId -ErrorAction SilentlyContinue
			if ($p) { $total += $p.WorkingSet64 / 1MB }
		}
		return $total
	}

	[psobject] SampleWindow([int]$seconds) {
		$this.LastFailure = $null
		try {
			# Re-discover: WebView2 spawns/retires subprocesses over time, so
			# a PID list captured once would drift out of date mid-run.
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			$cpuStart = $this.TotalCpuSeconds()
			$wallStart = Get-Date

			$rssSamples = New-Object System.Collections.Generic.List[double]
			$hostRssSamples = New-Object System.Collections.Generic.List[double]

			for ($t = 0; $t -lt $seconds; $t++) {
				Start-Sleep -Seconds 1
				$this.WebViewProcessIds = $this.FindWebViewProcessIds()
				$rssSamples.Add($this.TotalRssMb())
				$hostProc = Get-Process -Id $this.HostProcessId -ErrorAction SilentlyContinue
				if (-not $hostProc) {
					# Distinguishes "the host exited" from a sampling
					# exception (the catch below) - see
					# [SampleFailureClassifier]'s own doc comment for why the
					# old single "did the app exit?" message was replaced.
					$this.LastFailure = [UiProcessSampler]::ClassifyHostExit($this.HostProcess, $this.HostProcessId)
					return $null
				}
				$hostRssSamples.Add($hostProc.WorkingSet64 / 1MB)
			}

			$cpuEnd = $this.TotalCpuSeconds()
			$wallSeconds = ((Get-Date) - $wallStart).TotalSeconds
			$cpuSeconds = $cpuEnd - $cpuStart
			$logicalCores = (Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors

			return [pscustomobject]@{
				wallSeconds         = [math]::Round($wallSeconds, 2)
				cpuSeconds          = [math]::Round($cpuSeconds, 3)
				cpuPercentOfOneCore = [math]::Round(($cpuSeconds / $wallSeconds) * 100, 2)
				cpuPercentOfMachine = [math]::Round((($cpuSeconds / $wallSeconds) * 100) / $logicalCores, 3)
				peakTotalRssMb      = [math]::Round(($rssSamples | Measure-Object -Maximum).Maximum, 1)
				meanTotalRssMb      = [math]::Round(($rssSamples | Measure-Object -Average).Average, 1)
				peakHostRssMb       = [math]::Round(($hostRssSamples | Measure-Object -Maximum).Maximum, 1)
				webviewProcessCount = $this.WebViewProcessIds.Count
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
