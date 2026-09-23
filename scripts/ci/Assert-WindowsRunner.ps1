<#
.SYNOPSIS
	Fails loudly, listing every missing or wrong tool, when the `windows`
	GitLab runner host cannot run the CI jobs.

.DESCRIPTION
	Runs first in every `windows` job (.gitlab/ci/templates.yml `.windows`).
	Required (exit 1 when any is missing/wrong):
	  - git >= 2.31 (GIT_CONFIG_COUNT line-ending override)
	  - rustup, and rustc/cargo on the rust-toolchain.toml channel with the
	    x86_64-pc-windows-msvc target
	  - MSVC link.exe (VS Build Tools VC.Tools.x86.x64, found via vswhere)
	  - node on NODE_MAJOR (default 24) and corepack (pnpm is provisioned per
	    job by Enter-WindowsCi.ps1)
	  - %SystemRoot%\System32	ar.exe (cargo-deny archive extraction)
	  - Pester 3.x/4.x as the highest installed version: scripts/perf/tests
	    use Pester 3 syntax (`Should Be`), which Pester 5 rejects, and
	    Run-PesterTests.ps1 imports the highest installed version.
	Informational only: Windows PowerShell version, WebView2 runtime (not
	needed to build/bundle - NSIS embeds the bootstrapper - or for
	`cargo xtask test`; only a live app run needs it).

.EXAMPLE
	.\scripts\ci\Assert-WindowsRunner.ps1

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Assert-WindowsRunner.ps1 (item 11-3)
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateRange(1, 99)]
	[int]$NodeMajor = $(if ($env:NODE_MAJOR) { [int]$env:NODE_MAJOR } else { 24 })
)

#region Script Execution

try {
	$ErrorActionPreference = "Stop"
	. (Join-Path $PSScriptRoot "CiCommon.ps1")
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	Set-Location $repoRoot

	$check = [RunnerCheck]::new($repoRoot, $NodeMajor)
	$check.Run()
	if ($check.Failures.Count -gt 0) {
		Write-CiLog "windows runner is missing required tooling:" -Level Failure
		foreach ($failure in $check.Failures) {
			Write-CiLog "  - $failure" -Level Failure
		}
		Exit 1
	}
	Write-CiLog "windows runner tooling OK" -Level Success
	Exit 0
}
catch {
	Write-Host "ERROR: Assert-WindowsRunner failed: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}

#endregion

#region Classes

class RunnerCheck {
	[string]$RepoRoot
	[int]$NodeMajor
	[System.Collections.Generic.List[string]]$Failures

	RunnerCheck([string]$RepoRoot, [int]$NodeMajor) {
		$this.RepoRoot = $RepoRoot
		$this.NodeMajor = $NodeMajor
		$this.Failures = [System.Collections.Generic.List[string]]::new()
	}

	[void] Run() {
		Write-CiLog "Windows PowerShell $($global:PSVersionTable.PSVersion) on $([Environment]::OSVersion.VersionString)" -Level Debug
		$this.CheckGit()
		$this.CheckRust()
		$this.CheckMsvc()
		$this.CheckNode()
		$this.CheckTar()
		$this.CheckPester()
		$this.ReportWebView2()
	}

	[void] Fail([string]$Message) {
		$this.Failures.Add($Message)
	}

	[bool] HasCommand([string]$Name) {
		return $null -ne (Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue)
	}

	[void] CheckGit() {
		$version = Get-CiNativeOutputOrNull git --version
		if (-not $version) {
			$this.Fail("git not found on PATH")
			return
		}
		Write-CiLog $version -Level Debug
		if ($version -match "(\d+)\.(\d+)") {
			$parsed = [version]"$($Matches[1]).$($Matches[2])"
			if ($parsed -lt [version]"2.31") {
				$this.Fail("git $parsed is older than 2.31 (GIT_CONFIG_COUNT unsupported)")
			}
		}
		else {
			$this.Fail("cannot parse git version from '$version'")
		}
	}

	[void] CheckRust() {
		$toolchainFile = Join-Path $this.RepoRoot "rust-toolchain.toml"
		$channelLine = Select-String -Path $toolchainFile -Pattern '^\s*channel\s*=\s*"([^"]+)"' | Select-Object -First 1
		if (-not $channelLine) {
			$this.Fail("no channel in rust-toolchain.toml")
			return
		}
		$channel = $channelLine.Matches[0].Groups[1].Value
		if (-not $this.HasCommand("rustup")) {
			$this.Fail("rustup not found on PATH")
			return
		}
		# rustc/cargo resolve through rust-toolchain.toml from the repo root.
		$rustc = Get-CiNativeOutputOrNull rustc --version
		if (-not $rustc) {
			$this.Fail("rustc for toolchain $channel unavailable (rustup toolchain install $channel)")
		}
		elseif (-not $rustc.StartsWith("rustc $channel")) {
			$this.Fail("rustc reports '$rustc', expected channel $channel")
		}
		else {
			Write-CiLog $rustc -Level Debug
		}
		$cargo = Get-CiNativeOutputOrNull cargo --version
		if (-not $cargo) {
			$this.Fail("cargo for toolchain $channel unavailable")
		}
		$targets = Get-CiNativeOutputOrNull rustup target list --installed
		if (-not $targets -or ($targets -split "`n" | ForEach-Object { $_.Trim() }) -notcontains "x86_64-pc-windows-msvc") {
			$this.Fail("rust target x86_64-pc-windows-msvc not installed for $channel")
		}
	}

	[void] CheckMsvc() {
		$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
		if (-not (Test-Path $vswhere)) {
			$this.Fail("vswhere.exe not found at '$vswhere' (Visual Studio Build Tools missing)")
			return
		}
		$linker = Get-CiNativeOutputOrNull $vswhere -latest -products "*" -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find "VC\Tools\MSVC\**\bin\Hostx64\x64\link.exe"
		if (-not $linker) {
			$this.Fail("MSVC link.exe not found (VS Build Tools component Microsoft.VisualStudio.Component.VC.Tools.x86.x64)")
			return
		}
		Write-CiLog "link.exe: $(($linker -split "`n")[0])" -Level Debug
	}

	[void] CheckNode() {
		$node = Get-CiNativeOutputOrNull node --version
		if (-not $node) {
			$this.Fail("node not found on PATH")
		}
		elseif ($node -notmatch "^v$($this.NodeMajor)\.") {
			$this.Fail("node $node found, expected major $($this.NodeMajor)")
		}
		else {
			Write-CiLog "node $node" -Level Debug
		}
		if (-not $this.HasCommand("corepack")) {
			$this.Fail("corepack not found on PATH (ships with Node $($this.NodeMajor))")
		}
	}

	[void] CheckTar() {
		$tar = Join-Path $env:SystemRoot "System32\tar.exe"
		if (-not (Test-Path $tar)) {
			$this.Fail("$tar not found (built into Windows Server 2019+)")
		}
	}

	[void] CheckPester() {
		$pester = Get-Module -ListAvailable -Name Pester | Sort-Object Version -Descending | Select-Object -First 1
		if (-not $pester) {
			$this.Fail("Pester not installed (scripts/perf/tests would be skipped silently)")
			return
		}
		if ($pester.Version.Major -ge 5) {
			$this.Fail("highest Pester is $($pester.Version); scripts/perf/tests use Pester 3 syntax that Pester 5 rejects - uninstall Pester 5 or port the specs")
			return
		}
		Write-CiLog "Pester $($pester.Version)" -Level Debug
	}

	[void] ReportWebView2() {
		$keys = @(
			"HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
			"HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
		)
		foreach ($key in $keys) {
			$entry = Get-ItemProperty -Path $key -Name "pv" -ErrorAction SilentlyContinue
			if ($entry -and $entry.pv -and $entry.pv -ne "0.0.0.0") {
				Write-CiLog "info: WebView2 runtime $($entry.pv) present" -Level Debug
				return
			}
		}
		Write-CiLog "info: WebView2 runtime not found - fine for build/bundle/test, needed only for a live app run" -Level Debug
	}
}

#endregion
