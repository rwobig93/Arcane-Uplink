<#
.SYNOPSIS
	Upgrades a published Arcane Uplink setup.exe to a candidate setup.exe in
	place and asserts the service, data, ACLs, firewall rules and uninstall.

.DESCRIPTION
	Run this ONLY on a disposable, elevated Windows VM with no Arcane Uplink
	installed: it installs, upgrades and uninstalls the product for real. It
	refuses to run on a machine that already has an install unless
	-AllowExisting is passed.

	Sequence:
	1. Silent install of -OldInstaller (a published release such as v0.1.0 or
	   v0.5.0); the ArcaneUplinkAgent service must reach Running.
	2. A marker file is written under %ProgramData%\ArcaneUplink and the agent
	   gets -SettleSeconds to write history into its store.
	3. Silent install of -CandidateInstaller over it (/S, plus /UPDATE with
	   -AsUpdate, which is how the in-app updater runs it as SYSTEM).
	4. Assertions: one Add/Remove entry at the candidate version, service
	   running with delayed auto start and the new binary path, marker and
	   store.db intact (row counts too when -Sqlite3Path is given), the install
	   directory DACL grants non-administrators no write access, exactly the
	   two route-trace firewall rules and no legacy rule, the PawnIO payload
	   present, and uplink-ui.exe launched through explorer.exe runs unelevated.
	5. Silent uninstall: service, firewall rules, binaries and the Add/Remove
	   entry are gone; ProgramData is kept (a silent run answers No).

	Exit code 0 when every check passes, 1 otherwise. Needs Windows PowerShell
	5.1 and an elevated prompt.

.PARAMETER OldInstaller
	Path of the published arcane-uplink_<ver>_windows_x86_64-setup.exe.

.PARAMETER CandidateInstaller
	Path of the 1.0.0 candidate setup.exe (CI dist/).

.PARAMETER ExpectedVersion
	Version the Add/Remove entry must show after the upgrade. Defaults to the
	version in the candidate file name.

.PARAMETER InstallDir
	Install directory passed to both installers (/D=). Default
	%ProgramFiles%\Arcane Uplink.

.PARAMETER SettleSeconds
	Seconds the old agent runs before the upgrade, so it has history to keep.

.PARAMETER Sqlite3Path
	Optional sqlite3.exe; adds a per-table row count comparison of store.db.

.PARAMETER AsUpdate
	Pass /UPDATE to the candidate, mimicking the in-app updater.

.PARAMETER AllowExisting
	Run even when an Arcane Uplink install is already registered.

.PARAMETER KeepInstalled
	Skip the final uninstall (leaves the candidate installed for manual checks).

.EXAMPLE
	powershell -NoProfile -ExecutionPolicy Bypass -File packaging\windows\tests\Test-UpgradeFromRelease.ps1 `
		-OldInstaller C:\vm\arcane-uplink_0.5.0_windows_x86_64-setup.exe `
		-CandidateInstaller C:\vm\arcane-uplink_1.0.0_windows_x86_64-setup.exe -AsUpdate

.NOTES
	Author: Arcane Uplink
	Source: packaging/windows/tests/Test-UpgradeFromRelease.ps1
#>

[CmdletBinding()]
param(
	[Parameter(Mandatory = $true)]
	[ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
	[string] $OldInstaller,

	[Parameter(Mandatory = $true)]
	[ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
	[string] $CandidateInstaller,

	[Parameter(Mandatory = $false)]
	[string] $ExpectedVersion,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string] $InstallDir = (Join-Path $env:ProgramFiles "Arcane Uplink"),

	[Parameter(Mandatory = $false)]
	[ValidateRange(0, 600)]
	[int] $SettleSeconds = 20,

	[Parameter(Mandatory = $false)]
	[string] $Sqlite3Path,

	[Parameter(Mandatory = $false)]
	[switch] $AsUpdate,

	[Parameter(Mandatory = $false)]
	[switch] $AllowExisting,

	[Parameter(Mandatory = $false)]
	[switch] $KeepInstalled
)

#region Classes
class Logger {
	static [void] Log([string] $message, [string] $color) {
		Write-Host $message -ForegroundColor $color
	}
}

class Results {
	static [System.Collections.ArrayList] $Items = (New-Object System.Collections.ArrayList)

	static [bool] Check([string] $what, [scriptblock] $test) {
		$passed = $false
		$detail = ""
		try {
			$passed = [bool](& $test)
		} catch {
			$detail = $PSItem.ToString()
		}
		[void][Results]::Items.Add([pscustomobject]@{ Passed = $passed; What = $what; Detail = $detail })
		if ($passed) {
			[Logger]::Log("  ok   - $what", "Green")
		} else {
			[Logger]::Log("  FAIL - $what $detail", "Red")
		}
		return $passed
	}

	static [int] FailureCount() {
		return @([Results]::Items | Where-Object { -not $_.Passed }).Count
	}
}

class Product {
	static [string] $ServiceName = "ArcaneUplinkAgent"
	static [string] $UninstallKey = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Arcane Uplink"
	static [string] $FirewallGroup = "Arcane Uplink"
	static [string[]] $FirewallRules = @(
		"Arcane Uplink - route trace replies (ICMPv4)",
		"Arcane Uplink - route trace replies (ICMPv6)"
	)
	static [string[]] $LegacyFirewallRules = @(
		"Arcane Uplink Agent - ICMPv4 Time Exceeded",
		"Arcane Uplink Agent - ICMPv4 Destination Unreachable",
		"Arcane Uplink Agent - ICMPv6 Time Exceeded",
		"Arcane Uplink Agent - ICMPv6 Destination Unreachable"
	)
	static [string] $DataDir = (Join-Path $env:ProgramData "ArcaneUplink")

	static [bool] IsElevated() {
		$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
		return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}

	static [bool] IsRegistered() {
		return (Test-Path -LiteralPath ([Product]::UninstallKey))
	}

	static [string] RegisteredVersion() {
		return [string](Get-ItemProperty -LiteralPath ([Product]::UninstallKey) -ErrorAction Stop).DisplayVersion
	}

	static [string] ServiceStatus() {
		$svc = Get-Service -Name ([Product]::ServiceName) -ErrorAction SilentlyContinue
		if ($null -eq $svc) { return "Missing" }
		return [string]$svc.Status
	}

	static [bool] WaitServiceStatus([string] $status, [int] $timeoutSeconds) {
		$deadline = (Get-Date).AddSeconds($timeoutSeconds)
		while ((Get-Date) -lt $deadline) {
			if ([Product]::ServiceStatus() -eq $status) { return $true }
			Start-Sleep -Milliseconds 500
		}
		return ([Product]::ServiceStatus() -eq $status)
	}

	static [int] RunInstaller([string] $path, [string[]] $arguments) {
		$process = Start-Process -FilePath $path -ArgumentList $arguments -Wait -PassThru
		return $process.ExitCode
	}

	# Row counts per table through sqlite3.exe, "" when no sqlite3 is configured.
	static [hashtable] StoreCounts([string] $sqlite3, [string] $db) {
		$counts = @{}
		$tables = & $sqlite3 -readonly $db "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
		foreach ($table in @($tables)) {
			if ([string]::IsNullOrWhiteSpace($table)) { continue }
			$counts[$table] = [int64](& $sqlite3 -readonly $db "SELECT COUNT(*) FROM `"$table`"")
		}
		return $counts
	}

	# True when the principal (SID or well-known name) has any write-capable
	# allow ACE on the directory.
	static [bool] HasWriteAccess([string] $path, [string[]] $sids) {
		$acl = Get-Acl -LiteralPath $path
		$write = [System.Security.AccessControl.FileSystemRights]::WriteData -bor `
			[System.Security.AccessControl.FileSystemRights]::AppendData -bor `
			[System.Security.AccessControl.FileSystemRights]::Delete
		foreach ($rule in $acl.Access) {
			if ($rule.AccessControlType -ne "Allow") { continue }
			$sid = $rule.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value
			if (($sids -contains $sid) -and (($rule.FileSystemRights -band $write) -ne 0)) { return $true }
		}
		return $false
	}
}

class ElevationProbe {
	static [object] $Probe

	# Resolved at run time: a type from Add-Type is unknown when the class is parsed.
	static [object] Load() {
		if ($null -ne [ElevationProbe]::Probe) { return [ElevationProbe]::Probe }
		[ElevationProbe]::Probe = Add-Type -Namespace Uplink -Name TokenProbe -PassThru -MemberDefinition @"
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool GetTokenInformation(IntPtr token, int infoClass, out int info, int length, out int returned);
[DllImport("kernel32.dll")]
public static extern bool CloseHandle(IntPtr handle);
"@
		return [ElevationProbe]::Probe
	}

	# TokenElevation (20) of the process, via a query-only token handle.
	static [bool] IsElevated([System.Diagnostics.Process] $process) {
		$native = [ElevationProbe]::Load()
		$token = [IntPtr]::Zero
		if (-not $native::OpenProcessToken($process.Handle, 0x0008, [ref]$token)) {
			throw "OpenProcessToken failed for pid $($process.Id)"
		}
		try {
			$value = 0
			$returned = 0
			if (-not $native::GetTokenInformation($token, 20, [ref]$value, 4, [ref]$returned)) {
				throw "GetTokenInformation failed for pid $($process.Id)"
			}
			return ($value -ne 0)
		} finally {
			[void]$native::CloseHandle($token)
		}
	}
}
#endregion

#region Script Execution
try {
	[Logger]::Log("Arcane Uplink upgrade-from-release test", "Cyan")
	if (-not [Product]::IsElevated()) {
		throw "run this script from an elevated PowerShell prompt on a disposable VM"
	}
	if ([Product]::IsRegistered() -and -not $AllowExisting) {
		throw "Arcane Uplink is already installed here; use a clean VM (or pass -AllowExisting)"
	}
	if ([string]::IsNullOrEmpty($ExpectedVersion)) {
		if ((Split-Path -Leaf $CandidateInstaller) -match "^arcane-uplink_(.+?)_windows_") {
			$ExpectedVersion = $Matches[1]
		} else {
			throw "cannot read the version from '$CandidateInstaller'; pass -ExpectedVersion"
		}
	}
	$OldInstaller = (Resolve-Path -LiteralPath $OldInstaller).Path
	$CandidateInstaller = (Resolve-Path -LiteralPath $CandidateInstaller).Path
	$marker = Join-Path ([Product]::DataDir) "upgrade-marker.txt"
	$dbPath = Join-Path ([Product]::DataDir) "store.db"
	$installArgs = @("/S", "/D=$InstallDir")

	[Logger]::Log("== installing the published release", "Cyan")
	$code = [Product]::RunInstaller($OldInstaller, $installArgs)
	[void][Results]::Check("published installer exits 0 (got $code)", { $code -eq 0 })
	[void][Results]::Check("service reaches Running after the published install", { [Product]::WaitServiceStatus("Running", 60) })
	$oldVersion = if ([Product]::IsRegistered()) { [Product]::RegisteredVersion() } else { "?" }
	[Logger]::Log("   published version: $oldVersion", "DarkGray")

	Set-Content -LiteralPath $marker -Value "preserved" -Encoding ASCII
	[Logger]::Log("== letting the agent write history for $SettleSeconds s", "Cyan")
	Start-Sleep -Seconds $SettleSeconds
	$countsBefore = $null
	if ($Sqlite3Path -and (Test-Path -LiteralPath $dbPath)) {
		$countsBefore = [Product]::StoreCounts($Sqlite3Path, $dbPath)
	}

	[Logger]::Log("== installing the candidate over it", "Cyan")
	$candidateArgs = $installArgs
	if ($AsUpdate) { $candidateArgs = @("/S", "/UPDATE", "/D=$InstallDir") }
	$code = [Product]::RunInstaller($CandidateInstaller, $candidateArgs)
	[void][Results]::Check("candidate installer exits 0 (got $code)", { $code -eq 0 })

	[void][Results]::Check("service Running after the upgrade", { [Product]::WaitServiceStatus("Running", 60) })
	[void][Results]::Check("Add/Remove shows $ExpectedVersion", { [Product]::RegisteredVersion() -eq $ExpectedVersion })
	[void][Results]::Check("installed agent reports $ExpectedVersion", {
		"$(& (Join-Path $InstallDir "uplink-agent.exe") version)".Trim() -eq $ExpectedVersion
	})
	[void][Results]::Check("data folder was not moved aside", {
		@(Get-ChildItem -LiteralPath $env:ProgramData -Filter "ArcaneUplink.untrusted-*").Count -eq 0 -and
		@(Get-ChildItem -LiteralPath ([Product]::DataDir) -Filter "*.untrusted-*").Count -eq 0
	})
	[void][Results]::Check("exactly one Add/Remove entry named Arcane Uplink", {
		@(Get-ChildItem "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall" | Where-Object {
			(Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue).DisplayName -eq "Arcane Uplink"
		}).Count -eq 1
	})
	[void][Results]::Check("service binary lives in $InstallDir", {
		(Get-CimInstance Win32_Service -Filter "Name='$([Product]::ServiceName)'").PathName -like "*$InstallDir*uplink-agent.exe*"
	})
	[void][Results]::Check("service keeps delayed automatic start", {
		(Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\$([Product]::ServiceName)").DelayedAutostart -eq 1
	})
	[void][Results]::Check("data marker survived", { (Get-Content -LiteralPath $marker -Raw).Trim() -eq "preserved" })
	[void][Results]::Check("store.db survived", { Test-Path -LiteralPath $dbPath })
	if ($null -ne $countsBefore) {
		$countsAfter = [Product]::StoreCounts($Sqlite3Path, $dbPath)
		foreach ($table in $countsBefore.Keys) {
			[void][Results]::Check("store table '$table' kept its rows ($($countsBefore[$table]) -> $($countsAfter[$table]))", {
				$countsAfter.ContainsKey($table) -and $countsAfter[$table] -ge $countsBefore[$table]
			})
		}
	}

	$usersSids = @("S-1-5-32-545", "S-1-5-11", "S-1-1-0")
	[void][Results]::Check("install directory grants Users/Authenticated Users/Everyone no write access", {
		-not [Product]::HasWriteAccess($InstallDir, $usersSids)
	})
	[void][Results]::Check("resources\scripts grants non-administrators no write access", {
		-not [Product]::HasWriteAccess((Join-Path $InstallDir "resources\scripts"), $usersSids)
	})
	[void][Results]::Check("install directory DACL is protected from parent inheritance", {
		(Get-Acl -LiteralPath $InstallDir).AreAccessRulesProtected
	})
	[void][Results]::Check("data directory grants non-administrators no access", {
		$acl = Get-Acl -LiteralPath ([Product]::DataDir)
		-not ($acl.Access | Where-Object {
			$_.AccessControlType -eq "Allow" -and
			($usersSids -contains $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value)
		})
	})

	foreach ($rule in [Product]::FirewallRules) {
		[void][Results]::Check("firewall rule present exactly once: $rule", {
			@(Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue).Count -eq 1
		})
	}
	[void][Results]::Check("no legacy firewall rule and no duplicates in the group", {
		$legacy = @([Product]::LegacyFirewallRules | ForEach-Object { Get-NetFirewallRule -DisplayName $_ -ErrorAction SilentlyContinue })
		$group = @(Get-NetFirewallRule -Group ([Product]::FirewallGroup) -ErrorAction SilentlyContinue)
		($legacy.Count -eq 0) -and ($group.Count -eq [Product]::FirewallRules.Count)
	})
	foreach ($file in @("pawnio\PawnIO_setup.exe", "pawnio\IntelMSR.bin", "pawnio\AMDFamily17.bin", "uplink-ui.exe", "uplink-agent.exe", "uninstall.exe")) {
		[void][Results]::Check("installed file present: $file", { Test-Path -LiteralPath (Join-Path $InstallDir $file) })
	}

	[Logger]::Log("== launching uplink-ui.exe the way the installer's finish page does", "Cyan")
	if (Get-Process -Name "explorer" -ErrorAction SilentlyContinue) {
		$uiExe = Join-Path $InstallDir "uplink-ui.exe"
		Start-Process -FilePath (Join-Path $env:WINDIR "explorer.exe") -ArgumentList "`"$uiExe`""
		$ui = $null
		$deadline = (Get-Date).AddSeconds(30)
		while ((Get-Date) -lt $deadline -and $null -eq $ui) {
			$ui = Get-Process -Name "uplink-ui" -ErrorAction SilentlyContinue | Select-Object -First 1
			if ($null -eq $ui) { Start-Sleep -Milliseconds 500 }
		}
		[void][Results]::Check("uplink-ui.exe starts through explorer.exe", { $null -ne $ui })
		if ($null -ne $ui) {
			[void][Results]::Check("uplink-ui.exe runs unelevated", { -not [ElevationProbe]::IsElevated($ui) })
			Stop-Process -Id $ui.Id -Force -ErrorAction SilentlyContinue
		}
	} else {
		[Logger]::Log("  skip - no interactive shell (explorer.exe) in this session; check unelevated launch by hand", "Yellow")
	}

	if (-not $KeepInstalled) {
		[Logger]::Log("== uninstalling", "Cyan")
		# _?= keeps the uninstaller in-process so -Wait covers the whole removal.
		$code = [Product]::RunInstaller((Join-Path $InstallDir "uninstall.exe"), @("/S", "_?=$InstallDir"))
		[void][Results]::Check("uninstaller exits 0 (got $code)", { $code -eq 0 })
		[void][Results]::Check("service removed", { [Product]::ServiceStatus() -eq "Missing" })
		[void][Results]::Check("Add/Remove entry removed", { -not [Product]::IsRegistered() })
		[void][Results]::Check("no Arcane Uplink firewall rules left", {
			@(Get-NetFirewallRule -Group ([Product]::FirewallGroup) -ErrorAction SilentlyContinue).Count -eq 0
		})
		[void][Results]::Check("agent and UI binaries removed", {
			-not (Test-Path -LiteralPath (Join-Path $InstallDir "uplink-agent.exe")) -and
			-not (Test-Path -LiteralPath (Join-Path $InstallDir "uplink-ui.exe"))
		})
		[void][Results]::Check("ProgramData kept by a silent uninstall", { Test-Path -LiteralPath $marker })
		# The in-process uninstaller leaves itself and the folder behind.
		Remove-Item -LiteralPath (Join-Path $InstallDir "uninstall.exe") -Force -ErrorAction SilentlyContinue
		Remove-Item -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue
	}

	$failures = [Results]::FailureCount()
	if ($failures -eq 0) {
		[Logger]::Log("PASS: $($OldInstaller | Split-Path -Leaf) -> $($CandidateInstaller | Split-Path -Leaf)", "Green")
		exit 0
	}
	[Logger]::Log("FAILED: $failures check(s)", "Red")
	exit 1
} catch {
	[Logger]::Log("FAILURE: $($PSItem.ToString())", "Red")
	exit 1
}
#endregion
