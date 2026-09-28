<#
.SYNOPSIS
	Runs the reachability drop-localisation lab in a privileged Linux container.
.DESCRIPTION
	Builds docker/reachability-lab and runs docker/reachability-lab/lab.sh, which creates a
	client - r1 - r2 - r3 - target network-namespace topology, injects tc netem loss or
	iptables drops at a chosen hop and asserts the blamed hop with both the privileged
	trippy-core prober and the degraded ICMP datagram prober (item 2-6).
	Requires Docker Desktop with Linux containers.
.PARAMETER Scenario
	Scenarios to run; all when omitted.
.EXAMPLE
	.\scripts\test-reachability-netns.ps1
.EXAMPLE
	.\scripts\test-reachability-netns.ps1 -Scenario iptables-drop-hop3, silent-hop2
.NOTES
	Author: Rick Wobig
	Source: https://gitlab.wobig.tech/applications/arcane-uplink
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateSet("healthy", "netem-loss-hop2", "iptables-drop-hop3", "destination-drop", "silent-hop2", "firewall-silent-hops")]
	[string[]] $Scenario = @()
)

#region Script Execution
try {
	$startTime = Get-Date
	$lab = [ReachabilityLab]::new((Split-Path -Parent $PSScriptRoot))
	if (-not $lab.BuildImage()) {
		throw "docker build of $($lab.Image) failed"
	}
	$exitCode = $lab.Run($Scenario)
	if ($exitCode -ne 0) {
		throw "reachability lab failed with exit code $exitCode"
	}
	[Logger]::Logger.LogDisplay("Reachability lab passed", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}
#endregion

#region Classes
class Logger {
	static [Logger] $Logger = [Logger]::new()

	[void] Log([string] $message) {
		Write-Verbose $message
	}

	[void] LogDisplay([string] $message, [string] $color) {
		Write-Host $message -ForegroundColor $color
	}
}

class ScriptControl {
	static [void] StopExecution([datetime] $startTime) {
		$elapsed = (Get-Date) - $startTime
		[Logger]::Logger.LogDisplay("Finished in $([math]::Round($elapsed.TotalSeconds, 1))s", "Cyan")
		Exit 0
	}

	static [void] StopOnFailure([string] $message) {
		[Logger]::Logger.LogDisplay("FAILURE: $message", "Red")
		Exit 1
	}
}

class ReachabilityLab {
	[string] $RepoRoot
	[string] $Image = "arcane-uplink-reachability-lab:latest"
	[string[]] $Volumes = @(
		"arcane-uplink-reachability-target:/target",
		"arcane-uplink-reachability-cargo-registry:/usr/local/cargo/registry"
	)

	ReachabilityLab([string] $repoRoot) {
		$this.RepoRoot = $repoRoot
	}

	[bool] BuildImage() {
		try {
			[Logger]::Logger.LogDisplay("Building $($this.Image)", "Cyan")
			& docker build --tag $this.Image (Join-Path $this.RepoRoot "docker/reachability-lab") | Out-Host
			return $global:LASTEXITCODE -eq 0
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	[int] Run([string[]] $scenarios) {
		try {
			$arguments = @("run", "--rm", "--privileged", "--cap-add", "NET_ADMIN", "--mount", "type=bind,source=$($this.RepoRoot),target=/work")
			foreach ($volume in $this.Volumes) {
				$arguments += @("--volume", $volume)
			}
			$arguments += @($this.Image, "bash", "/work/docker/reachability-lab/lab.sh")
			$arguments += $scenarios
			[Logger]::Logger.LogDisplay("Running lab scenarios: $(if ($scenarios.Count) { $scenarios -join ', ' } else { 'all' })", "Cyan")
			& docker @arguments | Out-Host
			return $global:LASTEXITCODE
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return 1
		}
	}
}
#endregion
