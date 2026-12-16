<#
.SYNOPSIS
	Frees Docker Desktop disk space used by this repo's Linux build caches.

.DESCRIPTION
	Removes the Linux target volumes the xtask and test scripts create, prunes
	unused images and trims the BuildKit cache to 5GB, then reports
	`docker system df` before and after. The cargo registry and rustup volumes
	are kept, as is every volume not named in -VolumeName. Docker must be running.

	With -Compact the WSL VM is shut down and docker_data.vhdx is compacted with
	Optimize-VHD -Mode Full, which returns the freed space to Windows. This needs
	an elevated session and the Hyper-V PowerShell module, and stops Docker
	Desktop's engine until it is started again.

	With -RegisterScheduledTask a weekly elevated task running this script with
	-Compact is created, or updated when it already exists. Nothing is cleaned
	in that run.

	Supports -WhatIf to list what would be removed without changing anything.

.PARAMETER VolumeName
	Volumes to remove. Defaults to the Linux target volumes used by
	`cargo xtask docker-cargo*`, `test-network-linux` / `build-ebpf` and
	`test-installs-linux`.

.PARAMETER KeepStorage
	BuildKit cache size to keep, passed to `docker builder prune --keep-storage`.

.PARAMETER Compact
	Shut down WSL and compact the Docker Desktop vhdx afterwards.

.PARAMETER VhdxPath
	Docker Desktop data disk. Defaults to %LOCALAPPDATA%\Docker\wsl\disk\docker_data.vhdx.

.PARAMETER RegisterScheduledTask
	Register or update the weekly elevated compaction task and exit.

.PARAMETER TaskName
	Name of the scheduled task.

.EXAMPLE
	scripts/Clear-DockerBuildCache.ps1 -WhatIf

.EXAMPLE
	scripts/Clear-DockerBuildCache.ps1 -Compact

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/Clear-DockerBuildCache.ps1
#>

[CmdletBinding(SupportsShouldProcess = $true)]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string[]]$VolumeName = @("arcane-uplink-linux-target", "uplink-installs-linux-target", "arcane-uplink-net-linux-target"),

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^\d+[KMGT]?B$")]
	[string]$KeepStorage = "5GB",

	[Parameter(Mandatory = $false)]
	[switch]$Compact,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$VhdxPath = (Join-Path $env:LOCALAPPDATA "Docker\wsl\disk\docker_data.vhdx"),

	[Parameter(Mandatory = $false)]
	[switch]$RegisterScheduledTask,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$TaskName = "Arcane Uplink Docker Compact"
)

$ErrorActionPreference = "Stop"

#region Script Execution
try {
	if ($RegisterScheduledTask) {
		[DockerCache]::AssertElevated()
		if ($PSCmdlet.ShouldProcess($TaskName, "Register weekly elevated task running -Compact")) {
			[DockerCache]::RegisterTask($TaskName, $PSCommandPath, $VhdxPath)
			Write-Host "Registered scheduled task '$TaskName'" -ForegroundColor Green
		}
		Exit 0
	}

	if ($Compact) {
		[DockerCache]::AssertElevated()
		[DockerCache]::AssertHyperV()
		if (-not (Test-Path -LiteralPath $VhdxPath)) {
			throw "Docker data disk not found: $VhdxPath"
		}
	}

	[DockerCache]::AssertDockerRunning()
	$vhdxBefore = if ($Compact) { (Get-Item -LiteralPath $VhdxPath).Length } else { 0 }

	Write-Host "Docker disk usage before:" -ForegroundColor Cyan
	[DockerCache]::Run("docker", @("system", "df"))

	$existing = [DockerCache]::ExistingVolumes($VolumeName)
	foreach ($volume in $VolumeName) {
		if ($existing -notcontains $volume) {
			Write-Host "Volume $volume not present, skipping" -ForegroundColor DarkGray
		}
		elseif ($PSCmdlet.ShouldProcess($volume, "docker volume rm")) {
			if (-not [DockerCache]::TryRun("docker", @("volume", "rm", $volume))) {
				Write-Host "Could not remove $volume (in use by a container?)" -ForegroundColor Yellow
			}
		}
	}
	if ($PSCmdlet.ShouldProcess("unused images", "docker image prune -a -f")) {
		[DockerCache]::Run("docker", @("image", "prune", "-a", "-f"))
	}
	if ($PSCmdlet.ShouldProcess("BuildKit cache", "docker builder prune -f --keep-storage $KeepStorage")) {
		[DockerCache]::Run("docker", @("builder", "prune", "-f", "--keep-storage", $KeepStorage))
	}

	Write-Host "Docker disk usage after:" -ForegroundColor Cyan
	[DockerCache]::Run("docker", @("system", "df"))

	if ($Compact -and $PSCmdlet.ShouldProcess($VhdxPath, "wsl --shutdown and Optimize-VHD -Mode Full")) {
		[DockerCache]::Run("wsl", @("--shutdown"))
		Optimize-VHD -Path $VhdxPath -Mode Full
		$vhdxAfter = (Get-Item -LiteralPath $VhdxPath).Length
		Write-Host "vhdx size: $([DockerCache]::FormatSize($vhdxBefore)) -> $([DockerCache]::FormatSize($vhdxAfter))" -ForegroundColor Green
	}
	Exit 0
}
catch {
	Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}
#endregion Script Execution

#region Classes
class DockerCache {
	static [void] AssertDockerRunning() {
		$null = & docker info 2>&1
		if ($LASTEXITCODE -ne 0) {
			throw "Docker is not running or not reachable; start Docker Desktop and retry"
		}
	}

	static [void] AssertElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		$principal = New-Object Security.Principal.WindowsPrincipal($identity)
		if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
			throw "This option needs an elevated (Run as administrator) PowerShell session"
		}
	}

	static [void] AssertHyperV() {
		if (-not (Get-Command -Name Optimize-VHD -ErrorAction SilentlyContinue)) {
			throw "Optimize-VHD not found; enable the Hyper-V PowerShell module (Enable-WindowsOptionalFeature -Online -FeatureName Microsoft-Hyper-V-Management-PowerShell)"
		}
	}

	static [string[]] ExistingVolumes([string[]]$names) {
		$listed = @(& docker volume ls --quiet)
		if ($LASTEXITCODE -ne 0) {
			throw "docker volume ls failed"
		}
		return @($names | Where-Object { $listed -contains $_ })
	}

	static [void] Run([string]$command, [string[]]$arguments) {
		& $command @arguments | Out-Host
		if ($LASTEXITCODE -ne 0) {
			throw "$command $($arguments -join " ") failed with exit code $LASTEXITCODE"
		}
	}

	static [bool] TryRun([string]$command, [string[]]$arguments) {
		& $command @arguments | Out-Host
		return ($LASTEXITCODE -eq 0)
	}

	static [string] FormatSize([long]$bytes) {
		return ("{0:N1} GB" -f ($bytes / 1GB))
	}

	static [string] TaskArguments([string]$scriptPath, [string]$vhdxPath) {
		return "-NoProfile -ExecutionPolicy Bypass -File `"$scriptPath`" -Compact -VhdxPath `"$vhdxPath`""
	}

	static [void] RegisterTask([string]$name, [string]$scriptPath, [string]$vhdxPath) {
		$action = New-ScheduledTaskAction -Execute "powershell.exe" -Argument ([DockerCache]::TaskArguments($scriptPath, $vhdxPath))
		$trigger = New-ScheduledTaskTrigger -Weekly -DaysOfWeek Sunday -At "03:00"
		$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
		$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
		$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Hours 2)
		$null = Register-ScheduledTask -TaskName $name -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force
	}
}
#endregion Classes
