<#
.SYNOPSIS
	Pester spec for Invoke-UpgradeMatrix.ps1. The setup.exe files are empty, the
	upgrade test is a stub and every look at the machine is mocked; nothing is
	installed, uninstalled or removed outside a folder under %TEMP%.

.DESCRIPTION
	Written against Windows PowerShell's built-in Pester 3.x syntax, like
	scripts/perf/tests. Run with:
	powershell -NoProfile -Command "Invoke-Pester packaging/windows/tests"

	Only the classes are loaded: the script body would run the matrix.

.NOTES
	Author: Rick Wobig
	Source: packaging/windows/tests/Invoke-UpgradeMatrix.Tests.ps1
#>

$ErrorActionPreference = "Stop"

$source = Get-Content -Path (Join-Path $PSScriptRoot "Invoke-UpgradeMatrix.ps1") -Raw
$classes = [regex]::Match($source, "(?s)#region Classes\r?\n(.*?)#endregion").Groups[1].Value
. ([scriptblock]::Create($classes))

$root = Join-Path ([IO.Path]::GetTempPath()) ("uplink-matrix-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
$installers = Join-Path $root "installers"
$output = Join-Path $root "results"
$calls = Join-Path $root "calls.txt"
$stub = Join-Path $root "stub.ps1"

New-Item -ItemType Directory -Path $installers, $output -Force | Out-Null
foreach ($name in @("1.10.0", "0.5.0", "1.9.0")) {
	New-Item -ItemType File -Path (Join-Path $installers "arcane-uplink_${name}_windows_x86_64-setup.exe") | Out-Null
}
New-Item -ItemType File -Path (Join-Path $installers "arcane-uplink_1.9.0_windows_x86_64-setup.exe.sig") | Out-Null

# Stands in for Test-UpgradeFromRelease.ps1: records its arguments and fails the 0.5.0 update run.
Set-Content -LiteralPath $stub -Encoding ASCII -Value @"
param([string] `$OldInstaller, [string] `$CandidateInstaller, [string] `$InstallDir, [switch] `$AsUpdate)
Add-Content -LiteralPath '$calls' -Value "`$(Split-Path -Leaf `$OldInstaller) `$(Split-Path -Leaf `$CandidateInstaller) `$([bool]`$AsUpdate) `$InstallDir"
if (`$AsUpdate -and `$OldInstaller -like '*_0.5.0_*') { exit 1 }
exit 0
"@

try {
	Describe "upgrade matrix" {
		BeforeEach {
			Remove-Item -LiteralPath $calls -ErrorAction SilentlyContinue
			$matrix = [UpgradeMatrix]::new($installers, $output, $stub)
			# Paths that do not exist, in case a mock is ever missing.
			$matrix.InstallDir = Join-Path $root "Program Files\Arcane Uplink"
			$matrix.DataDir = Join-Path $root "data"
			$matrix.UninstallKey = Join-Path $root "uninstall-key"
			$matrix.ServiceName = "UplinkMatrixTestNoSuchService"
			Mock Start-Process { throw "nothing may be started" }
			Mock Get-Service { }
		}

		It "pairs every older version with the highest one, without and with -AsUpdate" {
			$rows = $matrix.Plan()
			($rows | ForEach-Object { "$($_.From) $($_.To) $($_.AsUpdate)" }) -join "; " |
				Should Be "v0.5.0 v1.10.0 False; v0.5.0 v1.10.0 True; v1.9.0 v1.10.0 False; v1.9.0 v1.10.0 True"
		}

		It "needs two installers" {
			$matrix.InstallerDir = $output
			{ $matrix.Plan() } | Should Throw "at least two"
		}

		foreach ($case in @(
			@{ Name = "installed app"; Leaf = "uninstall-key" },
			@{ Name = "data folder"; Leaf = "data" }
		)) {
			It "refuses to run when it finds: $($case.Name)" {
				$present = Join-Path $root $case.Leaf
				New-Item -ItemType Directory -Path $present | Out-Null
				try {
					{ $matrix.Run() } | Should Throw $case.Name
					(Test-Path -LiteralPath $calls) | Should Be $false
					(Test-Path -LiteralPath $present) | Should Be $true
				} finally {
					Remove-Item -LiteralPath $present
				}
			}
		}

		It "refuses to run where the service exists" {
			Mock Get-Service { [pscustomobject]@{ Status = "Stopped" } }
			{ $matrix.Run() } | Should Throw "service"
			(Test-Path -LiteralPath $calls) | Should Be $false
		}

		It "runs every pair, reports a failing one and writes the table" {
			$matrix.Run() | Should Be $false
			$run = @(Get-Content -LiteralPath $calls)
			$run.Count | Should Be 4
			$run[1] | Should Be "arcane-uplink_0.5.0_windows_x86_64-setup.exe arcane-uplink_1.10.0_windows_x86_64-setup.exe True $($matrix.InstallDir)"
			$table = @(Get-Content -LiteralPath $matrix.TablePath)
			@($table | Where-Object { $_ -like "*| passed |" }).Count | Should Be 3
			@($table | Where-Object { $_ -like "*v0.5.0 (-AsUpdate) | v1.10.0 |*| FAILED (exit 1) |" }).Count | Should Be 1
		}

		It "removes the data folder of each run" {
			$data = $matrix.DataDir
			Mock Test-Path { $script:dataPresent } -ParameterFilter { $LiteralPath -eq $data }
			Mock Remove-Item { $script:dataPresent = $false } -ParameterFilter { $LiteralPath -eq $data }
			$script:dataPresent = $true
			$matrix.CleanUp()
			$script:dataPresent | Should Be $false
			Assert-MockCalled Start-Process -Times 0 -Scope It
		}

		It "stops after a run whose leftovers cannot be removed" {
			$key = $matrix.UninstallKey
			$script:looks = 0
			# Clean at the start, registered from the first run on.
			Mock Test-Path { $script:looks++; $script:looks -gt 1 } -ParameterFilter { $LiteralPath -eq $key }
			$matrix.Run() | Should Be $false
			@(Get-Content -LiteralPath $calls).Count | Should Be 1
			@(Get-Content -LiteralPath $matrix.TablePath | Where-Object { $_ -like "| pending |*not run, left over*" }).Count | Should Be 3
		}
	}
}
finally {
	Remove-Item -LiteralPath $root -Recurse -Force
}
