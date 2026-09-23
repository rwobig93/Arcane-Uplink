<#
.SYNOPSIS
	CI build:windows (item 11-5): NSIS installer renamed to the contract asset
	name in a flat dist directory and checksummed. Always UNSIGNED - the
	release pipeline's release:sign job signs (scripts/ci/release-sign.sh).

.DESCRIPTION
	Runs in the `windows` job session after Enter-WindowsCi.ps1 (pnpm and
	cargo-deny on PATH). Steps:
	  1. RELEASE_SKIP=1 (release:version dotenv): log and exit 0.
	  2. Version: RELEASE_VERSION (release pipeline, stamped with
	     `cargo xtask version write`) or `cargo xtask version current`
	     (manual MR build).
	  3. `cargo xtask build --release` (stages the release sidecar with the
	     host triple - no hard-coded triple), then `pnpm --dir ui tauri build`
	     (bundle.targets ["nsis"], ui/src-tauri/tauri.windows.conf.json).
	  4. Exactly one target/release/bundle/nsis/*-setup.exe carrying the
	     version -> dist/arcane-uplink_<V>_windows_x86_64-setup.exe; fails if
	     an MSI was produced.
	  5. `cargo xtask checksums dist` (before release:sign adds the .sig).
	  6. Fails if the makensis.exe tauri-bundler used is older than 3.11
	     (CVE-2023-37378: insecure temp dir when the installer runs as
	     SYSTEM, which the in-app updater does).
	This job runs repo code (build.rs, npm lifecycle scripts) on a shared
	shell host, so it never receives the updater signing key.

.PARAMETER DistDir
	Output directory, relative to the repo root.

.EXAMPLE
	.\scripts\ci\Build-Windows.ps1 -DistDir dist

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Build-Windows.ps1 (item 11-5)
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$DistDir = "dist"
)

#region Script Execution

try {
	$ErrorActionPreference = "Stop"
	. (Join-Path $PSScriptRoot "CiCommon.ps1")
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	Set-Location $repoRoot

	if ($env:RELEASE_SKIP -eq "1") {
		Write-CiLog "RELEASE_SKIP=1 - no release-worthy commits since the latest v* tag; nothing to do"
		Exit 0
	}

	$build = [WindowsBuild]::new($repoRoot, (Join-Path $repoRoot $DistDir))
	$build.Run()
	Exit 0
}
catch {
	Write-Host "ERROR: Build-Windows failed: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}

#endregion

#region Classes

class WindowsBuild {
	[string]$RepoRoot
	[string]$Dist
	[string]$Version

	WindowsBuild([string]$RepoRoot, [string]$Dist) {
		$this.RepoRoot = $RepoRoot
		$this.Dist = $Dist
	}

	[string] InstallerName() {
		return "arcane-uplink_$($this.Version)_windows_x86_64-setup.exe"
	}

	[void] Run() {
		$this.ResolveVersion()
		$this.Compile()
		$this.Collect()
		Invoke-CiNative cargo xtask checksums $this.Dist
		$this.AssertNsisVersion()
		$this.Verify()
	}

	[void] ResolveVersion() {
		if ($env:RELEASE_VERSION) {
			$this.Version = $env:RELEASE_VERSION
		}
		elseif ($env:CI_PIPELINE_SOURCE -eq "parent_pipeline") {
			throw "RELEASE_VERSION missing in the release pipeline - release:version dotenv not received"
		}
		else {
			$this.Version = Get-CiNativeOutput cargo xtask version current
		}
		if ($this.Version -notmatch '^\d+\.\d+\.\d+$') {
			throw "not an X.Y.Z version: '$($this.Version)'"
		}
		Write-CiLog "building Windows artifacts for $($this.Version)"
		if ($env:RELEASE_VERSION) {
			Invoke-CiNative cargo xtask version write $this.Version
		}
	}

	[void] Compile() {
		$bundle = Join-Path $this.RepoRoot "target\release\bundle"
		foreach ($path in @($bundle, $this.Dist)) {
			if (Test-Path $path) {
				Remove-Item -Path $path -Recurse -Force
			}
		}
		New-Item -ItemType Directory -Path $this.Dist -Force | Out-Null
		Invoke-CiNative cargo xtask build --release
		Invoke-CiNative pnpm.cmd --dir ui tauri build
	}

	[void] Collect() {
		$bundle = Join-Path $this.RepoRoot "target\release\bundle"
		$msi = Join-Path $bundle "msi"
		if ((Test-Path $msi) -and (Get-ChildItem -Path $msi -Filter "*.msi" -File)) {
			throw "an MSI was bundled - tauri.windows.conf.json bundle.targets must be [`"nsis`"] only"
		}
		$nsis = Join-Path $bundle "nsis"
		$found = @()
		if (Test-Path $nsis) {
			$found = @(Get-ChildItem -Path $nsis -Filter "*-setup.exe" -File)
		}
		if ($found.Count -ne 1) {
			throw "expected exactly one NSIS installer in $nsis, found $($found.Count): $(($found | ForEach-Object { $_.Name }) -join ', ')"
		}
		if ($found[0].Name -notlike "*$($this.Version)*") {
			throw "installer '$($found[0].Name)' does not carry version $($this.Version) (version write missing?)"
		}
		$target = Join-Path $this.Dist $this.InstallerName()
		Copy-Item -LiteralPath $found[0].FullName -Destination $target -Force
		Write-CiLog "collected $($found[0].Name) -> $target"
	}

	# tauri-bundler 2.x (bundle/windows/nsis/mod.rs) runs
	# <tools>\NSIS\makensis.exe with <tools> = dirs::cache_dir()\tauri, i.e.
	# %LOCALAPPDATA%\tauri (bundle.useLocalToolsDir is not set). It only
	# re-downloads that directory when files are missing, so an NSIS cached by
	# an older tauri stays in use - hence an explicit version floor.
	[void] AssertNsisVersion() {
		$minimum = [version]"3.11"
		$makensis = Join-Path ([Environment]::GetFolderPath("LocalApplicationData")) "tauri\NSIS\makensis.exe"
		if (-not (Test-Path -LiteralPath $makensis -PathType Leaf)) {
			throw "makensis.exe not found at $makensis - tauri-bundler's NSIS location changed; update AssertNsisVersion"
		}
		$reported = Get-CiNativeOutput $makensis "/VERSION"
		$match = [regex]::Match($reported, '^v?(\d+)\.(\d+)')
		if (-not $match.Success) {
			throw "unexpected 'makensis /VERSION' output: '$reported'"
		}
		$found = [version]"$($match.Groups[1].Value).$($match.Groups[2].Value)"
		if ($found -lt $minimum) {
			throw "makensis $reported at $makensis is older than $minimum (CVE-2023-37378, insecure temp dir when the installer runs as SYSTEM) - delete $(Split-Path -Parent $makensis) so tauri-bundler downloads its current NSIS, then rebuild"
		}
		Write-CiLog "makensis $reported ($makensis) >= $minimum"
	}

	[void] Verify() {
		foreach ($file in @($this.InstallerName(), "$($this.InstallerName()).sha256")) {
			$path = Join-Path $this.Dist $file
			if (-not (Test-Path $path) -or (Get-Item $path).Length -eq 0) {
				throw "expected file missing or empty: $path"
			}
		}
		Get-ChildItem -Path $this.Dist -File | ForEach-Object { Write-CiLog "dist: $($_.Name) ($($_.Length) bytes)" -Level Debug }
		Write-CiLog "Windows artifacts ready in $($this.Dist)" -Level Success
	}
}

#endregion
