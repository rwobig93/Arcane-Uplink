<#
.SYNOPSIS
	Pester spec for the folder checks, agent stop, backup and version check of
	the installer hooks (packaging/windows/scripts). Works only on throw-away
	folders under %TEMP%; the installed product, its service and
	%ProgramData%\ArcaneUplink are never touched.

.DESCRIPTION
	Written against Windows PowerShell's built-in Pester 3.x syntax, like
	scripts/perf/tests. Run with:
	powershell -NoProfile -Command "Invoke-Pester packaging/windows/tests"

	Only an elevated process can create folders owned by Administrators, so the
	folder specs pass the current user as the trusted owner, and another SID
	where the owner must not be trusted. The installer is a 32-bit program and
	starts 32-bit PowerShell; run the suite there too
	(%SystemRoot%\SysWOW64\WindowsPowerShell\v1.0\powershell.exe).
#>

# As in the hooks, so an error that they would stop at fails the spec.
$ErrorActionPreference = "Stop"

$scriptsDir = Join-Path (Split-Path -Parent $PSScriptRoot) "scripts"
. (Join-Path $scriptsDir "common.ps1")

$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
# The CI runner may run as SYSTEM, which is trusted and already in the rules.
# An account that owns nothing here stands for the untrusted owner.
$stranger = "S-1-5-21-1-2-3-1001"
# Lets the unelevated test user keep access to what it restricts.
$trustee = if ($me -eq "S-1-5-18") { "BA" } else { $me }
$testSddl = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;$trustee)"
$root = Join-Path ([IO.Path]::GetTempPath()) ("uplink-installer-" + [guid]::NewGuid().ToString("N").Substring(0, 8))

function New-CaseDirectory {
	$path = Join-Path $root ([guid]::NewGuid().ToString("N").Substring(0, 8))
	[void][IO.Directory]::CreateDirectory($path)
	$path
}

function New-Junction {
	param([string] $Path, [string] $Target)
	& cmd.exe /c mklink /J "$Path" "$Target" | Out-Null
}

function New-File {
	param([string] $Path, [string] $Text = "x")
	[void][IO.Directory]::CreateDirectory((Split-Path -Parent $Path))
	[IO.File]::WriteAllText($Path, $Text)
}

function Get-Aside {
	param([string] $Path)
	@([IO.Directory]::GetFileSystemEntries((Split-Path -Parent $Path), ((Split-Path -Leaf $Path) + ".untrusted-*")))
}

# Links are removed first: a recursive delete must not reach their targets.
function Remove-CaseRoot {
	$pending = New-Object "Collections.Generic.Stack[string]"
	$pending.Push($root)
	while ($pending.Count -gt 0) {
		foreach ($directory in [IO.Directory]::GetDirectories($pending.Pop())) {
			if (Test-UplinkLink -Path $directory) { [IO.Directory]::Delete($directory) }
			else { $pending.Push($directory) }
		}
	}
	Remove-Item -LiteralPath $root -Recurse -Force
}

function Protect-TestInstallDirectory {
	param([string] $Path, [string] $Owner = $creator, [string] $ServicePath = "")
	Protect-UplinkInstallDirectory -InstallDir $Path -Sddl $testSddl -TrustedOwner $Owner `
		-ChildOwner "O:$me" -ServicePath $ServicePath
}

try {
	# The owner this process gives what it creates.
	[void][IO.Directory]::CreateDirectory($root)
	$creator = (Get-Acl -LiteralPath $root).GetOwner([Security.Principal.SecurityIdentifier]).Value

	Describe "Trusted owners" {
		It "accepts what SYSTEM, Administrators and TrustedInstaller own" {
			(Test-UplinkTrustedOwner -Path $env:ProgramData) | Should Be $true
			(Test-UplinkTrustedOwner -Path (Join-Path $env:SystemRoot "explorer.exe")) | Should Be $true
			($TrustedOwnerSids -contains "S-1-5-32-544") | Should Be $true
		}

		It "refuses Users, Everyone and a single account" {
			foreach ($sid in "S-1-5-32-545", "S-1-1-0", "S-1-5-11", "S-1-5-21-1-2-3-1001") {
				($TrustedOwnerSids -contains $sid) | Should Be $false
			}
		}
	}

	Describe "Protect-UplinkDataDirectory" {
		It "keeps the content of a trusted folder in place" {
			$data = Join-Path (New-CaseDirectory) "ArcaneUplink"
			New-File (Join-Path $data "store.db") "history"
			New-File (Join-Path $data "settings\alerts.msgpack") "settings"
			Protect-UplinkDataDirectory -Path $data -Sddl $testSddl -TrustedOwner $creator | Out-Null
			[IO.File]::ReadAllText((Join-Path $data "store.db")) | Should Be "history"
			[IO.File]::ReadAllText((Join-Path $data "settings\alerts.msgpack")) | Should Be "settings"
			@(Get-Aside $data).Count | Should Be 0
			(Get-Acl -LiteralPath $data).AreAccessRulesProtected | Should Be $true
		}

		It "creates a missing folder with only the given permissions" {
			$data = Join-Path (New-CaseDirectory) "ArcaneUplink"
			Protect-UplinkDataDirectory -Path $data -Sddl $testSddl -TrustedOwner $creator | Out-Null
			$acl = Get-Acl -LiteralPath $data
			$acl.AreAccessRulesProtected | Should Be $true
			$acl.Access.Count | Should Be 2
		}

		It "moves a folder with an untrusted owner aside, content included" {
			$data = Join-Path (New-CaseDirectory) "ArcaneUplink"
			New-File (Join-Path $data "store.db") "planted"
			# The replacement belongs to the test user as well, so the check
			# after creating it stops here; nothing planted is left either way.
			{ Protect-UplinkDataDirectory -Path $data -Sddl $testSddl -TrustedOwner $stranger 3>$null | Out-Null } | Should Throw
			$aside = @(Get-Aside $data)
			$aside.Count | Should Be 1
			[IO.File]::ReadAllText((Join-Path $aside[0] "store.db")) | Should Be "planted"
			[IO.File]::Exists((Join-Path $data "store.db")) | Should Be $false
		}

		It "moves a junction aside and leaves its target alone" {
			$case = New-CaseDirectory
			$data = Join-Path $case "ArcaneUplink"
			$target = Join-Path $case "target"
			New-File (Join-Path $target "store.db") "planted"
			New-Junction -Path $data -Target $target
			$before = (Get-Acl -LiteralPath $target).Sddl
			Protect-UplinkDataDirectory -Path $data -Sddl $testSddl -TrustedOwner $creator 3>$null | Out-Null
			(Test-UplinkLink -Path $data) | Should Be $false
			[IO.Directory]::GetFileSystemEntries($data).Count | Should Be 0
			(Test-UplinkLink -Path @(Get-Aside $data)[0]) | Should Be $true
			[IO.File]::ReadAllText((Join-Path $target "store.db")) | Should Be "planted"
			(Get-Acl -LiteralPath $target).Sddl | Should Be $before
		}

		It "moves a junction without a target and a plain file aside" {
			$case = New-CaseDirectory
			$gone = Join-Path $case "gone"
			[void][IO.Directory]::CreateDirectory($gone)
			$link = Join-Path $case "link"
			New-Junction -Path $link -Target $gone
			[IO.Directory]::Delete($gone)
			$file = Join-Path $case "file"
			New-File $file
			foreach ($data in $link, $file) {
				Protect-UplinkDataDirectory -Path $data -Sddl $testSddl -TrustedOwner $creator 3>$null | Out-Null
				[IO.Directory]::Exists($data) | Should Be $true
				(Test-UplinkLink -Path $data) | Should Be $false
				@(Get-Aside $data).Count | Should Be 1
			}
		}
	}

	Describe "Protect-UplinkInstallDirectory" {
		It "creates a missing folder, and only that one, restricted" {
			$install = Join-Path (New-CaseDirectory) "Tools\Arcane Uplink"
			Protect-TestInstallDirectory $install
			(Get-Acl -LiteralPath $install).AreAccessRulesProtected | Should Be $true
			(Get-Acl -LiteralPath (Split-Path -Parent $install)).AreAccessRulesProtected | Should Be $false
		}

		It "accepts an existing install and drops extra permissions on its files" {
			$install = New-CaseDirectory
			$agent = Join-Path $install "uplink-agent.exe"
			$script = Join-Path $install "resources\scripts\postinstall.ps1"
			New-File $agent "agent"
			New-File $script "script"
			& icacls.exe $script /grant "*S-1-1-0:(F)" | Out-Null
			Protect-TestInstallDirectory $install
			[IO.File]::ReadAllText($agent) | Should Be "agent"
			foreach ($path in $agent, $script, (Split-Path -Parent $script)) {
				$acl = Get-Acl -LiteralPath $path
				@($acl.Access | Where-Object { -not $_.IsInherited }).Count | Should Be 0
				$acl.Access.Count | Should Be 2
				$acl.GetOwner([Security.Principal.SecurityIdentifier]).Value | Should Be $me
			}
		}

		It "accepts an empty folder an administrator made in Explorer" {
			$install = New-CaseDirectory
			Protect-TestInstallDirectory $install -Owner $stranger
			(Get-Acl -LiteralPath $install).AreAccessRulesProtected | Should Be $true
		}

		It "refuses a folder with files and an untrusted owner, unchanged" {
			$install = New-CaseDirectory
			New-File (Join-Path $install "resources\scripts\common.ps1") "planted"
			$before = (Get-Acl -LiteralPath $install).Sddl
			{ Protect-TestInstallDirectory $install -Owner $stranger } | Should Throw "not empty"
			(Get-Acl -LiteralPath $install).Sddl | Should Be $before
		}

		It "refuses a link, except for the install the service runs from" {
			$case = New-CaseDirectory
			$target = Join-Path $case "target"
			New-File (Join-Path $target "uplink-agent.exe")
			$link = Join-Path $case "link"
			New-Junction -Path $link -Target $target
			{ Protect-TestInstallDirectory $link } | Should Throw "link"
			Protect-TestInstallDirectory $link -ServicePath (Join-Path $link "uplink-agent.exe")
		}

		It "refuses an install whose scripts folder is a link" {
			$case = New-CaseDirectory
			$install = Join-Path $case "install"
			$outside = Join-Path $case "outside"
			[void][IO.Directory]::CreateDirectory($outside)
			New-File (Join-Path $install "uplink-agent.exe")
			New-Junction -Path (Join-Path $install "resources") -Target $outside
			{ Protect-TestInstallDirectory $install } | Should Throw "resources"
		}

		It "does not follow other links while resetting permissions" {
			$case = New-CaseDirectory
			$install = Join-Path $case "install"
			$outside = Join-Path $case "outside"
			New-File (Join-Path $outside "system.dll")
			& icacls.exe (Join-Path $outside "system.dll") /grant "*S-1-1-0:(R)" | Out-Null
			$before = (Get-Acl -LiteralPath (Join-Path $outside "system.dll")).Sddl
			New-File (Join-Path $install "uplink-agent.exe")
			New-Junction -Path (Join-Path $install "extra") -Target $outside
			Protect-TestInstallDirectory $install
			(Get-Acl -LiteralPath (Join-Path $outside "system.dll")).Sddl | Should Be $before
		}

		It "refuses the root of a drive" {
			{ Protect-TestInstallDirectory "$env:SystemDrive\" } | Should Throw "root of a drive"
		}
	}

	Describe "Stop-UplinkAgentProcess" {
		It "ends agents started from the install folder and no others" {
			$case = New-CaseDirectory
			$install = Join-Path $case "Arcane Uplink"
			# The 64-bit program even when this runs in 32-bit PowerShell.
			$native = Join-Path $env:SystemRoot "Sysnative\ping.exe"
			if (-not [IO.File]::Exists($native)) { $native = Join-Path $env:SystemRoot "System32\ping.exe" }
			$started = @()
			try {
				foreach ($folder in $install, "$install 2") {
					[void][IO.Directory]::CreateDirectory($folder)
					$agent = Join-Path $folder "uplink-agent.exe"
					[IO.File]::Copy($native, $agent)
					$started += Start-Process -FilePath $agent -ArgumentList "-n 60 127.0.0.1" -WindowStyle Hidden -PassThru
				}
				@(Get-UplinkAgentProcess -InstallDir $install).ProcessId | Should Be $started[0].Id
				Stop-UplinkAgentProcess -InstallDir $install -GraceSeconds 0 | Out-Null
				$started[0].WaitForExit(5000) | Should Be $true
				$started[1].HasExited | Should Be $false
			} finally {
				foreach ($process in $started) {
					if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(5000) }
				}
			}
		}
	}

	Describe "Backup and rollback" {
		function New-TestInstall {
			$install = Join-Path (New-CaseDirectory) "install"
			New-File (Join-Path $install "uplink-ui.exe") "old ui"
			New-File (Join-Path $install "uplink-agent.exe") "old agent"
			New-File (Join-Path $install "resources\scripts\common.ps1") "old script"
			New-File (Join-Path $install "notes.txt") "mine"
			$install
		}

		It "puts every replaced file back" {
			$install = New-TestInstall
			$backup = "$install-backup"
			(Get-Item (Join-Path $install "uplink-ui.exe")).IsReadOnly = $true
			Save-UplinkInstall -InstallDir $install -BackupDir $backup
			[IO.File]::Exists((Join-Path $backup "notes.txt")) | Should Be $false
			New-File (Join-Path $install "uplink-ui.exe") "new ui"
			New-File (Join-Path $install "resources\scripts\common.ps1") "new script"
			[IO.File]::Delete((Join-Path $install "uplink-agent.exe"))
			Restore-UplinkInstall -InstallDir $install -BackupDir $backup
			[IO.File]::ReadAllText((Join-Path $install "uplink-ui.exe")) | Should Be "old ui"
			[IO.File]::ReadAllText((Join-Path $install "uplink-agent.exe")) | Should Be "old agent"
			[IO.File]::ReadAllText((Join-Path $install "resources\scripts\common.ps1")) | Should Be "old script"
		}

		It "refuses to start while a file is in use" {
			$install = New-TestInstall
			$held = [IO.File]::Open((Join-Path $install "uplink-agent.exe"), "Open", "Read", "Read")
			try {
				{ Save-UplinkInstall -InstallDir $install -BackupDir "$install-backup" -TimeoutSeconds 0 } | Should Throw "in use"
			} finally {
				$held.Dispose()
			}
			[IO.Directory]::Exists("$install-backup") | Should Be $false
		}

		It "has nothing to save on a first install" {
			$install = New-CaseDirectory
			Save-UplinkInstall -InstallDir $install -BackupDir "$install-backup"
			Restore-UplinkInstall -InstallDir $install -BackupDir "$install-backup"
			[IO.Directory]::GetFileSystemEntries($install).Count | Should Be 0
		}
	}

	Describe "Assert-UplinkAgentVersion" {
		$agent = Join-Path (New-CaseDirectory) "agent.cmd"

		It "accepts the expected version only" {
			New-File $agent "@echo 1.5.0"
			Assert-UplinkAgentVersion -AgentPath $agent -ExpectedVersion "1.5.0"
			{ Assert-UplinkAgentVersion -AgentPath $agent -ExpectedVersion "1.5.1" } | Should Throw "expected '1.5.1'"
		}

		It "refuses an agent without the version command, as in 1.4.0 and older" {
			New-File $agent "@echo unknown command 1>&2`r`n@exit /b 2"
			{ Assert-UplinkAgentVersion -AgentPath $agent -ExpectedVersion "1.5.0" 2>$null } | Should Throw
		}
	}

	Describe "Installer wiring" {
		$nsi = Get-Content -Raw (Join-Path $PSScriptRoot "..\installer.nsi")
		$postinstall = Get-Content -Raw (Join-Path $scriptsDir "postinstall.ps1")
		$section = $nsi.Substring($nsi.IndexOf("Section Install"))

		It "never skips a file" {
			$nsi | Should Match "(?m)^AllowSkipFiles off\s*$"
			$nsi | Should Not Match "AllowSkipFiles on"
		}

		It "runs only the uninstall hook from the install folder" {
			$hooks = [regex]::Matches($nsi, '\$\{UPLINK_POWERSHELL\} "([^"]+)"') | ForEach-Object { $_.Groups[1].Value }
			@($hooks | Where-Object { $_ -like '$INSTDIR*' }) | Should Be '$INSTDIR\resources\scripts\preuninstall.ps1'
			foreach ($hook in $hooks) {
				[IO.File]::Exists((Join-Path $scriptsDir (Split-Path -Leaf $hook))) | Should Be $true
			}
		}

		It "secures the folder and saves the old files before writing to it" {
			$secure = $section.IndexOf("!insertmacro UPLINK_HOOK_PREINSTALL")
			$backup = $section.IndexOf("!insertmacro UPLINK_HOOK_BACKUP")
			$write = $section.IndexOf('SetOutPath $INSTDIR')
			($secure -ge 0 -and $secure -lt $backup -and $backup -lt $write) | Should Be $true
		}

		It "answers every message box itself in a silent run" {
			foreach ($line in ($nsi -split "`r?`n" | Where-Object { $_ -match '^\s*MessageBox .*Arcane Uplink' })) {
				$line | Should Match "/SD (IDOK|IDCANCEL)"
			}
		}

		It "sets the same recovery actions in postinstall.ps1 and rollback.ps1" {
			$postinstall.Contains("actions= $ServiceRecoveryActions |") | Should Be $true
		}

		It "checks the data folder and version before the service is started" {
			($postinstall.IndexOf("Assert-UplinkAgentVersion") -lt $postinstall.IndexOf("Protect-UplinkDataDirectory")) | Should Be $true
			($postinstall.IndexOf("Protect-UplinkDataDirectory") -lt $postinstall.IndexOf("Start-Service")) | Should Be $true
		}
	}
} finally {
	Remove-CaseRoot
}
