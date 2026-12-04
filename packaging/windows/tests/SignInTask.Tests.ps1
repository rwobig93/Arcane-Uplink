<#
.SYNOPSIS
	Pester spec for Remove-UplinkSignInTask (packaging/windows/scripts/common.ps1),
	which the uninstaller runs through preuninstall.ps1 to delete every user's
	start-as-administrator-at-sign-in task. A stand-in scheduler records the
	calls, so no real Task Scheduler entry is read or changed.

.DESCRIPTION
	Written against Windows PowerShell's built-in Pester 3.x syntax, like
	scripts/perf/tests. Run with:
	powershell -NoProfile -Command "Invoke-Pester packaging/windows/tests"
#>

$scriptsDir = Join-Path (Split-Path -Parent $PSScriptRoot) "scripts"
. (Join-Path $scriptsDir "common.ps1")

function New-FakeScheduler {
	param(
		[string[]] $TaskNames = @(),
		[switch] $NoFolder
	)
	$log = New-Object System.Collections.ArrayList
	$folder = [pscustomobject]@{ Names = $TaskNames; Log = $log }
	$folder | Add-Member -MemberType ScriptMethod -Name GetTasks -Value {
		param($flags)
		[void]$this.Log.Add("GetTasks $flags")
		foreach ($name in $this.Names) { [pscustomobject]@{ Name = $name } }
	}
	$folder | Add-Member -MemberType ScriptMethod -Name DeleteTask -Value {
		param($name, $flags)
		[void]$this.Log.Add("DeleteTask $name")
	}
	$folder | Add-Member -MemberType ScriptMethod -Name DeleteFolder -Value {
		param($name, $flags)
		[void]$this.Log.Add("DeleteFolder $name")
	}
	$scheduler = [pscustomobject]@{ Folder = $folder; NoFolder = [bool]$NoFolder; Log = $log }
	$scheduler | Add-Member -MemberType ScriptMethod -Name GetFolder -Value {
		param($path)
		[void]$this.Log.Add("GetFolder $path")
		if ($this.NoFolder -and $path -ne "\") { throw "The system cannot find the file specified." }
		$this.Folder
	}
	$scheduler
}

Describe "Remove-UplinkSignInTask" {
	It "deletes every task in the app folder, hidden ones included, then the folder" {
		$scheduler = New-FakeScheduler -TaskNames @("Start at sign-in S-1-5-21-1-1001", "Start at sign-in S-1-5-21-1-1002")
		Remove-UplinkSignInTask -Scheduler $scheduler | Out-Null
		$scheduler.Log -join "|" | Should Be ("GetFolder \Arcane Uplink|GetTasks 1|" +
			"DeleteTask Start at sign-in S-1-5-21-1-1001|DeleteTask Start at sign-in S-1-5-21-1-1002|" +
			"GetFolder \|DeleteFolder Arcane Uplink")
	}

	It "removes an empty folder" {
		$scheduler = New-FakeScheduler
		Remove-UplinkSignInTask -Scheduler $scheduler | Out-Null
		$scheduler.Log -contains "DeleteFolder Arcane Uplink" | Should Be $true
	}

	It "does nothing when no task was ever created" {
		$scheduler = New-FakeScheduler -NoFolder
		$output = Remove-UplinkSignInTask -Scheduler $scheduler
		$scheduler.Log -join "|" | Should Be "GetFolder \Arcane Uplink"
		$output | Should Match "no sign-in tasks"
	}

	It "names the folder the app creates its tasks in" {
		$autostart = Get-Content -Raw (Join-Path $PSScriptRoot "..\..\..\crates\uplink-app\src\platform\autostart.rs")
		$autostart | Should Match 'pub const FOLDER: &''static str = "Arcane Uplink";'
		$SignInTaskFolder | Should Be "\Arcane Uplink"
	}
}

Describe "Uninstall hook" {
	It "runs Remove-UplinkSignInTask from preuninstall.ps1" {
		$preuninstall = Get-Content -Raw (Join-Path $scriptsDir "preuninstall.ps1")
		$preuninstall | Should Match "(?m)^\s*Remove-UplinkSignInTask\s*$"
	}
}
