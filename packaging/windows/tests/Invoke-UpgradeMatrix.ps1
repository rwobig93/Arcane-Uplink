<#
.SYNOPSIS
	Runs Test-UpgradeFromRelease.ps1 for every upgrade pair in a folder of
	published setup.exe files and records the results.

.DESCRIPTION
	Run this ONLY on a disposable, elevated Windows VM: every run installs and
	uninstalls Arcane Uplink for real and deletes %ProgramData%\ArcaneUplink. It
	refuses to start when the app, its service or its data folder is present.

	The highest version in -InstallerDir is the candidate. Every older version is
	upgraded to it twice, without and with -AsUpdate. Between runs the data
	folder is deleted, so an older release never starts on a newer database. When
	a run leaves the app behind and it cannot be removed, the remaining runs are
	not started.

	-OutputDir receives a transcript and a result table (Markdown). Exit code 0
	when every run passes, 1 otherwise. Needs Windows PowerShell 5.1.

.PARAMETER InstallerDir
	Folder with at least two arcane-uplink_<ver>_windows_x86_64-setup.exe files.

.PARAMETER OutputDir
	Folder for the transcript and the table. Default <InstallerDir>\results.

.EXAMPLE
	powershell -NoProfile -ExecutionPolicy Bypass -File C:\vm\Invoke-UpgradeMatrix.ps1 -InstallerDir C:\vm\installers

.NOTES
	Author: Rick Wobig
	Source: packaging/windows/tests/Invoke-UpgradeMatrix.ps1
#>

[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateScript({ Test-Path -LiteralPath $_ -PathType Container })]
	[string] $InstallerDir,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string] $OutputDir
)

#region Classes
class Logger {
	static [void] Log([string] $message, [string] $color) {
		Write-Host $message -ForegroundColor $color
	}
}

class UpgradeMatrix {
	[string] $InstallerDir
	[string] $OutputDir
	[string] $TestScript
	[string] $TablePath
	[string] $PowerShellExe = "powershell.exe"
	[string] $InstallDir = (Join-Path $env:ProgramFiles "Arcane Uplink")
	[string] $DataDir = (Join-Path $env:ProgramData "ArcaneUplink")
	[string] $UninstallKey = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arcane Uplink"
	[string] $ServiceName = "ArcaneUplinkAgent"

	UpgradeMatrix([string] $installerDir, [string] $outputDir, [string] $testScript) {
		$this.InstallerDir = $installerDir
		$this.OutputDir = $outputDir
		$this.TestScript = $testScript
		$this.TablePath = Join-Path $outputDir ("results-{0:yyyyMMdd-HHmmss}.md" -f (Get-Date))
	}

	# Each older version to the highest one, plain and as the in-app updater runs it.
	[object[]] Plan() {
		$installers = @(Get-ChildItem -LiteralPath $this.InstallerDir -File | ForEach-Object {
			if ($_.Name -match "^arcane-uplink_(\d+\.\d+\.\d+)_windows_x86_64-setup\.exe$") {
				[pscustomobject]@{ Version = [version]$Matches[1]; Path = $_.FullName }
			}
		} | Sort-Object Version)
		if ($installers.Count -lt 2) {
			throw "'$($this.InstallerDir)' needs at least two setup.exe files of different versions"
		}
		$candidate = $installers[-1]
		$rows = foreach ($old in $installers[0..($installers.Count - 2)]) {
			foreach ($asUpdate in @($false, $true)) {
				[pscustomobject]@{
					Date = "pending"
					From = "v$($old.Version)"
					To = "v$($candidate.Version)"
					AsUpdate = $asUpdate
					OldInstaller = $old.Path
					CandidateInstaller = $candidate.Path
					Result = "not run"
				}
			}
		}
		return @($rows)
	}

	# What of Arcane Uplink is on this machine; "" when it is clean.
	[string] Traces() {
		$found = @()
		if (Test-Path -LiteralPath $this.UninstallKey) { $found += "installed app" }
		if (Get-Service -Name $this.ServiceName -ErrorAction SilentlyContinue) { $found += "service" }
		if (Test-Path -LiteralPath $this.DataDir) { $found += "data folder" }
		return ($found -join ", ")
	}

	[int] RunPair([object] $row) {
		$arguments = @(
			"-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $this.TestScript,
			"-OldInstaller", $row.OldInstaller,
			"-CandidateInstaller", $row.CandidateInstaller,
			"-InstallDir", $this.InstallDir
		)
		if ($row.AsUpdate) { $arguments += "-AsUpdate" }
		$exe = $this.PowerShellExe
		# Written through the host so the transcript holds the output of the child.
		& $exe @arguments | ForEach-Object { Write-Host $_ }
		return $global:LASTEXITCODE
	}

	# Only called after Run found the machine clean, so all of this came from a test run.
	[void] CleanUp() {
		try {
			$uninstaller = Join-Path $this.InstallDir "uninstall.exe"
			if ((Test-Path -LiteralPath $this.UninstallKey) -and (Test-Path -LiteralPath $uninstaller)) {
				[Logger]::Log("== removing what the run left installed", "Cyan")
				Start-Process -FilePath $uninstaller -ArgumentList @("/S", "_?=$($this.InstallDir)") -Wait
				Remove-Item -LiteralPath $uninstaller -Force -ErrorAction SilentlyContinue
				Remove-Item -LiteralPath $this.InstallDir -Force -ErrorAction SilentlyContinue
			}
			if ((Test-Path -LiteralPath $this.UninstallKey) -or (Get-Service -Name $this.ServiceName -ErrorAction SilentlyContinue)) {
				return
			}
			if (Test-Path -LiteralPath $this.DataDir) {
				Remove-Item -LiteralPath $this.DataDir -Recurse -Force -ErrorAction Stop
			}
		} catch {
			[Logger]::Log("FAILURE: cleanup: $($PSItem.ToString())", "Red")
		}
	}

	[void] WriteTable([object[]] $rows) {
		$system = "Windows $([Environment]::OSVersion.Version)"
		$lines = @("| Date | From | To | Host | Result |", "| --- | --- | --- | --- | --- |")
		foreach ($row in $rows) {
			$from = $row.From
			if ($row.AsUpdate) { $from = "$($row.From) (-AsUpdate)" }
			$lines += "| $($row.Date) | $from | $($row.To) | $system | $($row.Result) |"
		}
		Set-Content -LiteralPath $this.TablePath -Value $lines -Encoding UTF8
	}

	# True when every run passed.
	[bool] Run() {
		$traces = $this.Traces()
		if ($traces) {
			throw "Arcane Uplink is present here ($traces); use a clean VM"
		}
		if (-not (Test-Path -LiteralPath $this.TestScript)) {
			throw "missing '$($this.TestScript)'; copy it next to this script"
		}
		$rows = $this.Plan()
		$this.WriteTable($rows)
		foreach ($row in $rows) {
			if ($traces) {
				$row.Result = "not run, left over from an earlier run: $traces"
			} else {
				[Logger]::Log("=== $($row.From) -> $($row.To), AsUpdate: $($row.AsUpdate)", "Cyan")
				$row.Date = Get-Date -Format "yyyy-MM-dd"
				try {
					$code = $this.RunPair($row)
					$row.Result = if ($code -eq 0) { "passed" } else { "FAILED (exit $code)" }
				} catch {
					$row.Result = "FAILED (did not run: $($PSItem.ToString()))"
				}
				$this.CleanUp()
				$traces = $this.Traces()
			}
			$this.WriteTable($rows)
		}
		Get-Content -LiteralPath $this.TablePath | ForEach-Object { Write-Host $_ }
		return (@($rows | Where-Object { $_.Result -ne "passed" }).Count -eq 0)
	}
}
#endregion

#region Script Execution
$exitCode = 1
$transcript = $false
try {
	$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
	if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
		throw "run this script from an elevated PowerShell prompt on a disposable VM"
	}
	$InstallerDir = (Resolve-Path -LiteralPath $InstallerDir).Path
	if (-not $OutputDir) { $OutputDir = Join-Path $InstallerDir "results" }
	$OutputDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir)
	New-Item -ItemType Directory -Path $OutputDir -Force -ErrorAction Stop | Out-Null

	$matrix = [UpgradeMatrix]::new($InstallerDir, $OutputDir, (Join-Path $PSScriptRoot "Test-UpgradeFromRelease.ps1"))
	Start-Transcript -LiteralPath ([IO.Path]::ChangeExtension($matrix.TablePath, ".log")) | Out-Null
	$transcript = $true
	if ($matrix.Run()) {
		[Logger]::Log("PASS: all runs passed. Table: $($matrix.TablePath)", "Green")
		$exitCode = 0
	} else {
		[Logger]::Log("FAILED: see the table and the transcript in $OutputDir", "Red")
	}
} catch {
	[Logger]::Log("FAILURE: $($PSItem.ToString())", "Red")
} finally {
	if ($transcript) { Stop-Transcript | Out-Null }
}
Exit $exitCode
#endregion
