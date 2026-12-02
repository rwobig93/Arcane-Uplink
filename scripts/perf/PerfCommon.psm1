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
