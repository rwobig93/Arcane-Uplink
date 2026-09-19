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

class UiProcessSampler {
	# Bundle identifier from ui/src-tauri/tauri.conf.json - WebView2 puts it
	# on each subprocess command line, which is how they are attributed to
	# this app rather than to any other WebView2 host on the machine.
	static [string]$Identifier = "dev.arcaneuplink.app"
	static [string[]]$HostNames = @("Arcane Uplink", "uplink-ui")

	[int]$HostProcessId
	[int[]]$WebViewProcessIds

	[bool] Discover() {
		try {
			$hostProc = Get-Process -Name ([UiProcessSampler]::HostNames) -ErrorAction SilentlyContinue |
				Sort-Object StartTime |
				Select-Object -First 1
			if (-not $hostProc) { return $false }
			$this.HostProcessId = $hostProc.Id
			$this.WebViewProcessIds = $this.FindWebViewProcessIds()
			return $true
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	[int[]] FindWebViewProcessIds() {
		$idFilter = [UiProcessSampler]::Identifier
		return @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" -ErrorAction SilentlyContinue |
			Where-Object { $_.CommandLine -like "*$idFilter*" } |
			ForEach-Object { $_.ProcessId })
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
				if (-not $hostProc) { return $null }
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
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $null
		}
	}
}
