<#
.SYNOPSIS
	Pester spec for the installer's refusal to put an older version over a newer
	one (UplinkCheckDowngrade in packaging/windows/installer.nsi). Compiles that
	function alone into a throw-away setup whose "installed version" is a
	temporary key under HKCU; the installed product is never read or changed.

.DESCRIPTION
	Written against Windows PowerShell's built-in Pester 3.x syntax, like
	scripts/perf/tests. Run with:
	powershell -NoProfile -Command "Invoke-Pester packaging/windows/tests"

	Needs the NSIS toolset the installer build provisions under
	%LOCALAPPDATA%\.cargo-packager; without it the compiled cases are skipped.
	The interactive cases open the warning for a moment and answer it.

.NOTES
	Author: Rick Wobig
	Source: packaging/windows/tests/Downgrade.Tests.ps1
#>

$ErrorActionPreference = "Stop"

$nsi = Get-Content -Raw (Join-Path $PSScriptRoot "..\installer.nsi")
$function = [regex]::Match($nsi, "(?ms)^Function UplinkCheckDowngrade\r?\n.*?^FunctionEnd").Value
$makensis = Join-Path $env:LOCALAPPDATA ".cargo-packager\NSIS\makensis.exe"
$hasNsis = Test-Path -LiteralPath $makensis
if (-not $hasNsis) {
	Write-Warning "no NSIS at $makensis; the compiled downgrade cases are skipped"
}

$id = [guid]::NewGuid().ToString("N").Substring(0, 8)
$root = Join-Path ([IO.Path]::GetTempPath()) "uplink-downgrade-$id"
$key = "Software\UplinkInstallerTest-$id"
$copy = Join-Path $root "store.db.pre-upgrade"
$marker = Join-Path $root "installed.txt"
$setups = @{}

Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class UplinkTestDialog {
	private delegate bool EnumProc(IntPtr window, IntPtr param);
	[DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr param);
	[DllImport("user32.dll")] private static extern bool EnumChildWindows(IntPtr parent, EnumProc callback, IntPtr param);
	[DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out int processId);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr window, StringBuilder text, int length);
	[DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int length);
	[DllImport("user32.dll")] private static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
	[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);

	public static IntPtr Find(int processId) {
		IntPtr found = IntPtr.Zero;
		EnumWindows((window, param) => {
			int owner;
			GetWindowThreadProcessId(window, out owner);
			var name = new StringBuilder(64);
			GetClassName(window, name, name.Capacity);
			if (owner == processId && name.ToString() == "#32770" && Text(window).Contains("anyway")) { found = window; return false; }
			return true;
		}, IntPtr.Zero);
		return found;
	}

	public static string Text(IntPtr dialog) {
		var all = new List<string>();
		EnumChildWindows(dialog, (window, param) => {
			var name = new StringBuilder(64);
			GetClassName(window, name, name.Capacity);
			var text = new StringBuilder(2048);
			GetWindowText(window, text, text.Capacity);
			if (name.ToString() == "Static" && text.Length > 0) all.Add(text.ToString());
			return true;
		}, IntPtr.Zero);
		return string.Join("\n", all.ToArray());
	}

	// DM_GETDEFID: the button Enter presses.
	public static int DefaultButton(IntPtr dialog) {
		return (int)(SendMessage(dialog, 0x400, IntPtr.Zero, IntPtr.Zero).ToInt64() & 0xFFFF);
	}
}
"@

# One setup per version it claims to be.
function Get-TestSetup {
	param([string] $Version)
	if (-not $setups.ContainsKey($Version)) {
		$path = Join-Path $root "setup-$($setups.Count).exe"
		$script = "$path.nsi"
		[IO.File]::WriteAllText($script, @"
Unicode true
!include LogicLib.nsh
!include FileFunc.nsh
!include WordFunc.nsh
OutFile "$path"
RequestExecutionLevel user
AutoCloseWindow true
!define PRODUCTNAME "Uplink Downgrade Test"
!define VERSION "$Version"
!define UNINSTKEY "$key"
!define UPLINK_UPGRADE_COPY "$copy"
Var PassiveMode
$function
Function .onInit
  `${GetOptions} `$CMDLINE "/P" `$PassiveMode
  IfErrors +2 0
    StrCpy `$PassiveMode 1
  Call UplinkCheckDowngrade
FunctionEnd
Page instfiles
Section
  FileOpen `$0 "$marker" w
  FileClose `$0
SectionEnd
"@)
		$output = & $makensis /V2 /WX $script
		if ($LASTEXITCODE -ne 0) { throw "makensis failed: $output" }
		$setups[$Version] = $path
	}
	$setups[$Version]
}

function Set-Installed {
	param([AllowNull()] [string] $Version)
	Remove-Item -LiteralPath "HKCU:\$key" -Recurse -Force -ErrorAction SilentlyContinue
	[void](New-Item -Path "HKCU:\$key")
	Set-ItemProperty -LiteralPath "HKCU:\$key" -Name UninstallString -Value "uninstall.exe"
	if ($null -ne $Version) {
		Set-ItemProperty -LiteralPath "HKCU:\$key" -Name DisplayVersion -Value $Version
	}
}

# Runs a setup and, when it warns, presses $Answer: "Default" or "OK".
function Invoke-TestSetup {
	param([string] $Version, [string[]] $Arguments = @(), [string] $Answer = "Default")
	$setup = Get-TestSetup $Version
	Remove-Item -LiteralPath $marker -ErrorAction SilentlyContinue
	$start = @{ FilePath = $setup; PassThru = $true }
	if ($Arguments.Count -gt 0) { $start.ArgumentList = $Arguments }
	$process = Start-Process @start
	# Without the handle, ExitCode stays empty once the process is gone.
	[void]$process.Handle
	$result = @{ Text = $null; DefaultButton = $null }
	try {
		$deadline = (Get-Date).AddSeconds(60)
		while (-not $process.WaitForExit(100)) {
			if ((Get-Date) -ge $deadline) { throw "the setup did not finish" }
			if ($null -ne $result.Text) { continue }
			$dialog = [UplinkTestDialog]::Find($process.Id)
			if ($dialog -eq [IntPtr]::Zero) { continue }
			$result.Text = [UplinkTestDialog]::Text($dialog)
			$result.DefaultButton = [UplinkTestDialog]::DefaultButton($dialog)
			$button = if ($Answer -eq "OK") { 1 } else { $result.DefaultButton }
			# WM_COMMAND, as the button itself sends it.
			[void][UplinkTestDialog]::PostMessage($dialog, 0x111, [IntPtr]$button, [IntPtr]::Zero)
		}
	} finally {
		if (-not $process.HasExited) { $process.Kill(); [void]$process.WaitForExit(5000) }
	}
	$result.ExitCode = $process.ExitCode
	$result.Installed = Test-Path -LiteralPath $marker
	$result
}

try {
	[void][IO.Directory]::CreateDirectory($root)

	Describe "Older over newer" {
		It "is checked in .onInit, before any page and section" {
			$function | Should Not BeNullOrEmpty
			$onInit = [regex]::Match($nsi, "(?ms)^Function \.onInit\r?\n.*?^FunctionEnd").Value
			$onInit | Should Match "(?m)^\s*Call UplinkCheckDowngrade\s*$"
		}

		It "points at the copy the service keeps" {
			$nsi | Should Match ([regex]::Escape('!define UPLINK_UPGRADE_COPY "$COMMONPROGRAMDATA\ArcaneUplink\store.db.pre-upgrade"'))
		}

		It "warns, names both versions and cancels by default" -Skip:(-not $hasNsis) {
			Set-Installed "1.10.0"
			$run = Invoke-TestSetup "1.9.9"
			$run.Text | Should Match "1\.10\.0 is installed"
			$run.Text | Should Match "older version 1\.9\.9"
			$run.Text | Should Match "may not be able to read the database"
			$run.Text | Should Not Match "store\.db"
			$run.DefaultButton | Should Be 2
			$run.ExitCode | Should Be 1
			$run.Installed | Should Be $false
		}

		It "installs on an explicit choice and mentions the database copy" -Skip:(-not $hasNsis) {
			Set-Installed "1.10.0"
			[IO.File]::WriteAllText($copy, "x")
			try {
				$run = Invoke-TestSetup "1.9.9" -Answer "OK"
			} finally {
				Remove-Item -LiteralPath $copy
			}
			$run.Text | Should Match ([regex]::Escape($copy))
			$run.ExitCode | Should Be 0
			$run.Installed | Should Be $true
		}

		It "refuses a silent or passive install with exit code 7" -Skip:(-not $hasNsis) {
			Set-Installed "1.10.0"
			foreach ($arguments in @("/S"), @("/S", "/UPDATE"), @("/P")) {
				$run = Invoke-TestSetup "1.9.9" -Arguments $arguments
				$run.Text | Should BeNullOrEmpty
				$run.ExitCode | Should Be 7
				$run.Installed | Should Be $false
			}
			(Get-ItemProperty -LiteralPath "HKCU:\$key").DisplayVersion | Should Be "1.10.0"
		}

		It "installs the same and a newer version silently" -Skip:(-not $hasNsis) {
			foreach ($case in @("1.9.9", "1.9.9"), @("1.9.9", "1.10.0"), @("1.0.0-rc.1", "1.0.0"),
				@("1.9.9+b", "1.9.9+a"), @("1.9.9", "1.9.9+7")) {
				Set-Installed $case[0]
				$run = Invoke-TestSetup $case[1] -Arguments "/S"
				"$($case -join ' to '): $($run.ExitCode) $($run.Installed)" | Should Be "$($case -join ' to '): 0 True"
			}
		}

		It "installs without asking the interactive way too" -Skip:(-not $hasNsis) {
			Set-Installed "1.9.9"
			$run = Invoke-TestSetup "1.9.9"
			$run.Text | Should BeNullOrEmpty
			$run.Installed | Should Be $true
		}

		It "installs when nothing is installed" -Skip:(-not $hasNsis) {
			Remove-Item -LiteralPath "HKCU:\$key" -Recurse -Force -ErrorAction SilentlyContinue
			(Invoke-TestSetup "1.9.9" -Arguments "/S").Installed | Should Be $true
		}

		It "counts a pre-release as older than its release" -Skip:(-not $hasNsis) {
			Set-Installed "1.0.0"
			(Invoke-TestSetup "1.0.0-rc.1" -Arguments "/S").ExitCode | Should Be 7
		}

		It "treats an unreadable installed version as possibly newer" -Skip:(-not $hasNsis) {
			foreach ($installed in "garbage", "1.2", $null) {
				Set-Installed $installed
				$silent = Invoke-TestSetup "1.9.9" -Arguments "/S"
				$silent.ExitCode | Should Be 7
				$silent.Installed | Should Be $false
			}
			Set-Installed "garbage"
			$run = Invoke-TestSetup "1.9.9"
			$run.Text | Should Match "cannot be read \('garbage'\)"
			$run.Text | Should Match "1\.9\.9"
			$run.ExitCode | Should Be 1
			(Invoke-TestSetup "1.9.9" -Answer "OK").Installed | Should Be $true
		}
	}
} finally {
	Remove-Item -LiteralPath "HKCU:\$key" -Recurse -Force -ErrorAction SilentlyContinue
	Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
