<#
.SYNOPSIS
	CI build:windows: NSIS installer renamed to the contract asset name in a
	flat dist directory and checksummed. Always UNSIGNED - the release
	pipeline's release:sign job signs (scripts/ci/release-sign.sh).

.DESCRIPTION
	Runs in the `windows` job session after Enter-WindowsCi.ps1. Steps:
	  1. RELEASE_SKIP=1 (release:version dotenv): log and exit 0.
	  2. Version: RELEASE_VERSION (release pipeline, stamped with
	     `cargo xtask version write`) or `cargo xtask version current`
	     (manual MR build).
	  3. `cargo build --release` of uplink-app (uplink-ui.exe) and
	     uplink-agent, then `cargo packager --formats nsis` with the
	     [package.metadata.packager] config of crates/uplink-app/Cargo.toml
	     (custom template packaging/windows/installer.nsi).
	  4. Exactly one target/release/packager/*-setup.exe carrying the version
	     -> dist/arcane-uplink_<V>_windows_x86_64-setup.exe.
	  5. `cargo xtask checksums dist` (before release:sign adds the .sig).
	  6. Fails if the makensis.exe cargo-packager used is older than 3.11
	     (CVE-2025-43715: local privilege escalation while the installer runs
	     as SYSTEM, which the in-app updater does).
	This job runs repo code (build.rs) on a shared shell host, so it never
	receives the updater signing key.

.PARAMETER DistDir
	Output directory, relative to the repo root.

.EXAMPLE
	.\scripts\ci\Build-Windows.ps1 -DistDir dist

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Build-Windows.ps1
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
	[NsisToolset]$Nsis

	WindowsBuild([string]$RepoRoot, [string]$Dist) {
		$this.RepoRoot = $RepoRoot
		$this.Dist = $Dist
		$this.Nsis = [NsisToolset]::new([NsisToolset]::DefaultRoot(), (Join-Path $RepoRoot "target\nsis-download"))
	}

	[string] InstallerName() {
		return "arcane-uplink_$($this.Version)_windows_x86_64-setup.exe"
	}

	[string] PackagerOut() {
		return Join-Path $this.RepoRoot "target\release\packager"
	}

	[void] Run() {
		$this.ResolveVersion()
		$this.Compile()
		$this.Collect()
		Invoke-CiNative cargo xtask checksums $this.Dist
		$this.Nsis.AssertVersion()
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

	# The windows runners have no cargo-packager preinstalled; install the pinned
	# release into the runner profile once and reuse it on later jobs.
	[void] EnsurePackager() {
		$wanted = "0.11.8"
		$reported = Get-CiNativeOutputOrNull cargo packager --version
		if ([string]$reported -match [regex]::Escape($wanted)) {
			Write-CiLog "cargo-packager $wanted already installed"
			return
		}
		Write-CiLog "installing cargo-packager $wanted"
		Invoke-CiNative cargo install cargo-packager --version $wanted --locked --force
	}

	[void] Compile() {
		foreach ($path in @($this.PackagerOut(), $this.Dist)) {
			if (Test-Path $path) {
				Remove-Item -Path $path -Recurse -Force
			}
		}
		New-Item -ItemType Directory -Path $this.Dist -Force | Out-Null
		Invoke-CiNative cargo build --release --locked -p uplink-app -p uplink-agent --features uplink-agent/https-checks
		$this.Nsis.Ensure()
		$this.EnsurePackager()
		# cargo-packager globs **/packager.{toml,json} from the working
		# directory before reading Cargo.toml metadata; running from the app
		# crate keeps that search away from target/.
		Push-Location (Join-Path $this.RepoRoot "crates\uplink-app")
		try {
			Invoke-CiNative cargo packager --release --formats nsis --packages uplink-app --out-dir $this.PackagerOut()
		}
		finally {
			Pop-Location
		}
	}

	[void] Collect() {
		$out = $this.PackagerOut()
		$found = @()
		if (Test-Path $out) {
			$found = @(Get-ChildItem -Path $out -Filter "*-setup.exe" -File)
		}
		if ($found.Count -ne 1) {
			throw "expected exactly one NSIS installer in $out, found $($found.Count): $(($found | ForEach-Object { $_.Name }) -join ', ')"
		}
		if ($found[0].Name -notlike "*$($this.Version)*") {
			throw "installer '$($found[0].Name)' does not carry version $($this.Version) (version write missing?)"
		}
		$target = Join-Path $this.Dist $this.InstallerName()
		Copy-Item -LiteralPath $found[0].FullName -Destination $target -Force
		Write-CiLog "collected $($found[0].Name) -> $target"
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

# cargo-packager 0.11.8 (src/package/nsis/mod.rs) runs
# <cache_dir>\.cargo-packager\NSIS\makensis.exe, cache_dir being
# %LOCALAPPDATA%. It only downloads that directory when it is missing or lacks
# one of its required files, and then fetches NSIS 3.09, which is older than
# the 3.11 floor. Ensure() therefore provisions a pinned newer NSIS plus the
# two plugins cargo-packager expects (the nsis_tauri_utils build must match its
# SHA-1 check), and AssertVersion() re-checks after packaging in case
# cargo-packager replaced the directory.
class NsisToolset {
	static [version]$Minimum = [version]"3.11"
	# SHA-1 DB14F8AF2EA346B786C6AE19343F61AAF5E09B8E, as pinned by tauri-bundler.
	static [string]$NsisUrl = "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip"
	static [string]$NsisSha256 = "BA63DFFC4410EE89193E1CB5A41989991BD77C61068DA17E3156D136B7B0B3D8"
	static [string]$NsisFolder = "nsis-3.13"
	static [string]$AppIdUrl = "https://github.com/tauri-apps/binary-releases/releases/download/nsis-plugins-v0/NSIS-ApplicationID.zip"
	static [string]$AppIdSha256 = "1C2772B0EDFB0F96A7524734D6C8FAC1FC011F26221FAF88F3ED2C950F0C06C0"
	# SHA-1 53A7CFAEB6A4A9653D6D5FBFF02A3C3B8720130A, as pinned by cargo-packager 0.11.8.
	static [string]$UtilsUrl = "https://github.com/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.2.1/nsis_tauri_utils.dll"
	static [string]$UtilsSha256 = "0EED48313A7F904D7CC1977B70000AB3F11F18CADC8E6A69B807D288CA71F9DB"
	static [string[]]$RequiredFiles = @(
		"makensis.exe",
		"Bin\makensis.exe",
		"Stubs\lzma-x86-unicode",
		"Stubs\lzma_solid-x86-unicode",
		"Plugins\x86-unicode\ApplicationID.dll",
		"Plugins\x86-unicode\nsis_tauri_utils.dll",
		"Include\MUI2.nsh",
		"Include\FileFunc.nsh",
		"Include\x64.nsh",
		"Include\nsDialogs.nsh",
		"Include\WinMessages.nsh"
	)

	[string]$Root
	[string]$Downloads

	# Where the files really live. Equals Root except when Root sits under
	# %windir% (the LocalSystem profile): makensis is 32-bit, so WOW64 file
	# system redirection would send its System32 accesses to SysWOW64. Then
	# Store is a locked-down directory outside %windir% and Root (plus its
	# SysWOW64 twin) are junctions to it.
	[string]$Store
	[string[]]$StoreSids = @("S-1-5-18", "S-1-5-32-544")

	NsisToolset([string]$Root, [string]$Downloads) {
		$this.Root = $Root
		$this.Downloads = $Downloads
		$this.Store = $Root
		if ([NsisToolset]::IsUnderWindir($Root, $env:windir)) {
			$this.Store = Join-Path $env:ProgramData "arcane-uplink-ci\cargo-packager\NSIS"
		}
	}

	static [string] DefaultRoot() {
		return Join-Path ([Environment]::GetFolderPath("LocalApplicationData")) ".cargo-packager\NSIS"
	}

	static [bool] IsUnderWindir([string]$Path, [string]$Windir) {
		if ([string]::IsNullOrWhiteSpace($Path) -or [string]::IsNullOrWhiteSpace($Windir)) {
			return $false
		}
		$full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\') + '\'
		$base = [System.IO.Path]::GetFullPath($Windir).TrimEnd('\') + '\'
		return $full.StartsWith($base, [System.StringComparison]::OrdinalIgnoreCase)
	}

	# Root plus, when Root is under %windir%\System32, the SysWOW64 path a
	# 32-bit process is redirected to.
	[string[]] LinkPaths() {
		$paths = @($this.Root)
		$system32 = (Join-Path $env:windir "System32") + '\'
		$full = [System.IO.Path]::GetFullPath($this.Root)
		if ($full.StartsWith($system32, [System.StringComparison]::OrdinalIgnoreCase)) {
			$paths += (Join-Path (Join-Path $env:windir "SysWOW64") $full.Substring($system32.Length))
		}
		return $paths
	}

	[void] SecureStore() {
		$base = Join-Path $env:ProgramData "arcane-uplink-ci"
		New-Item -ItemType Directory -Path $this.Store -Force | Out-Null
		$security = [System.Security.AccessControl.DirectorySecurity]::new()
		$security.SetAccessRuleProtection($true, $false)
		$inherit = [System.Security.AccessControl.InheritanceFlags]"ContainerInherit,ObjectInherit"
		foreach ($sid in $this.StoreSids) {
			$identity = [System.Security.Principal.SecurityIdentifier]::new($sid)
			$security.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($identity, "FullControl", $inherit, "None", "Allow"))
		}
		# Writes only the DACL; Set-Acl would also touch the SACL and need SeSecurityPrivilege.
		[System.IO.DirectoryInfo]::new($base).SetAccessControl($security)
	}

	[void] LinkRedirects() {
		if ($this.Store -eq $this.Root) {
			return
		}
		$this.SecureStore()
		foreach ($link in $this.LinkPaths()) {
			$item = Get-Item -LiteralPath $link -Force -ErrorAction SilentlyContinue
			if ($null -ne $item) {
				$isJunction = ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
				if ($isJunction -and $item.Target -contains $this.Store) {
					continue
				}
				if ($isJunction) {
					# Directory.Delete removes only the link, never the target's contents.
					[System.IO.Directory]::Delete($link, $false)
				}
				else {
					Remove-Item -LiteralPath $link -Recurse -Force
				}
			}
			New-Item -ItemType Directory -Path (Split-Path -Parent $link) -Force | Out-Null
			New-Item -ItemType Junction -Path $link -Target $this.Store | Out-Null
			Write-CiLog "junction $link -> $($this.Store)"
		}
	}

	[string] MakeNsis() {
		return Join-Path $this.Root "makensis.exe"
	}

	# Raw `makensis /VERSION` text (stdout and stderr, exit code ignored), or
	# $null when makensis.exe is missing or cannot be started.
	[string] ReadVersionText() {
		$makensis = $this.MakeNsis()
		if (-not (Test-Path -LiteralPath $makensis -PathType Leaf)) {
			return $null
		}
		try {
			$info = [System.Diagnostics.ProcessStartInfo]::new($makensis, "/VERSION")
			$info.UseShellExecute = $false
			$info.RedirectStandardOutput = $true
			$info.RedirectStandardError = $true
			$info.CreateNoWindow = $true
			$process = [System.Diagnostics.Process]::Start($info)
			$stdout = $process.StandardOutput.ReadToEndAsync()
			$stderr = $process.StandardError.ReadToEndAsync()
			if (-not $process.WaitForExit(60000)) {
				$process.Kill()
				return $null
			}
			return ($stdout.Result + "`n" + $stderr.Result).Trim()
		}
		catch {
			return "start failed: $($_.Exception.Message)"
		}
	}

	# $null when makensis.exe is missing or reports something unexpected.
	[version] InstalledVersion() {
		$reported = $this.ReadVersionText()
		if ($null -eq $reported) {
			return $null
		}
		$match = [regex]::Match($reported, '(?m)^\s*v?(\d+)\.(\d+)')
		if (-not $match.Success) {
			return $null
		}
		return [version]"$($match.Groups[1].Value).$($match.Groups[2].Value)"
	}

	# Every reason the toolset at Root is unusable; empty when it is usable.
	[string[]] Problems() {
		$problems = [System.Collections.Generic.List[string]]::new()
		$missing = @([NsisToolset]::RequiredFiles | Where-Object { -not (Test-Path -LiteralPath (Join-Path $this.Root $_) -PathType Leaf) })
		if ($missing.Count -gt 0) {
			$problems.Add("missing files: $($missing -join ', ')")
		}
		$utils = Join-Path $this.Root "Plugins\x86-unicode\nsis_tauri_utils.dll"
		if (Test-Path -LiteralPath $utils -PathType Leaf) {
			$actual = (Get-FileHash -LiteralPath $utils -Algorithm SHA256).Hash
			if ($actual -ne [NsisToolset]::UtilsSha256) {
				$problems.Add("nsis_tauri_utils.dll SHA-256 $actual, expected $([NsisToolset]::UtilsSha256)")
			}
		}
		$reported = $this.ReadVersionText()
		$found = $this.InstalledVersion()
		if ($null -eq $found) {
			$problems.Add("makensis /VERSION unreadable, output: '$reported'")
		}
		elseif ($found -lt [NsisToolset]::Minimum) {
			$problems.Add("makensis $found is older than $([NsisToolset]::Minimum)")
		}
		return $problems.ToArray()
	}

	[bool] IsUsable() {
		return $this.Problems().Count -eq 0
	}

	[void] Ensure() {
		$this.LinkRedirects()
		if ($this.IsUsable()) {
			Write-CiLog "NSIS $($this.InstalledVersion()) already provisioned at $($this.Root)"
			return
		}
		Write-CiLog "provisioning NSIS for cargo-packager at $($this.Root)"
		if (Test-Path $this.Downloads) {
			Remove-Item -Path $this.Downloads -Recurse -Force
		}
		New-Item -ItemType Directory -Path $this.Downloads -Force | Out-Null

		$nsisZip = $this.Fetch([NsisToolset]::NsisUrl, "nsis.zip", [NsisToolset]::NsisSha256)
		$appIdZip = $this.Fetch([NsisToolset]::AppIdUrl, "applicationid.zip", [NsisToolset]::AppIdSha256)
		$utils = $this.Fetch([NsisToolset]::UtilsUrl, "nsis_tauri_utils.dll", [NsisToolset]::UtilsSha256)

		$extracted = Join-Path $this.Downloads "extracted"
		Expand-Archive -LiteralPath $nsisZip -DestinationPath $extracted -Force
		$appIdDir = Join-Path $this.Downloads "applicationid"
		Expand-Archive -LiteralPath $appIdZip -DestinationPath $appIdDir -Force

		$staged = Join-Path $extracted ([NsisToolset]::NsisFolder)
		$plugins = Join-Path $staged "Plugins\x86-unicode"
		New-Item -ItemType Directory -Path $plugins -Force | Out-Null
		Copy-Item -LiteralPath (Join-Path $appIdDir "ReleaseUnicode\ApplicationID.dll") -Destination (Join-Path $plugins "ApplicationID.dll") -Force
		Copy-Item -LiteralPath $utils -Destination (Join-Path $plugins "nsis_tauri_utils.dll") -Force

		if (Test-Path -LiteralPath $this.Store) {
			Remove-Item -LiteralPath $this.Store -Recurse -Force
		}
		New-Item -ItemType Directory -Path (Split-Path -Parent $this.Store) -Force | Out-Null
		Move-Item -LiteralPath $staged -Destination $this.Store
		Remove-Item -Path $this.Downloads -Recurse -Force
		$this.LinkRedirects()

		$problems = $this.Problems()
		if ($problems.Count -gt 0) {
			throw "provisioned NSIS at $($this.Root) is unusable: $($problems -join '; ')"
		}
		Write-CiLog "NSIS $($this.InstalledVersion()) provisioned at $($this.Root)" -Level Success
	}

	[string] Fetch([string]$Url, [string]$Name, [string]$Sha256) {
		$path = Join-Path $this.Downloads $Name
		Invoke-WebRequest -Uri $Url -OutFile $path -UseBasicParsing
		$actual = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
		if ($actual -ne $Sha256) {
			throw "SHA-256 mismatch for $Url - expected $Sha256, got $actual"
		}
		return $path
	}

	[void] AssertVersion() {
		$makensis = $this.MakeNsis()
		$found = $this.InstalledVersion()
		if ($null -eq $found) {
			throw "makensis.exe missing or unreadable at $makensis - cargo-packager's NSIS location changed; update NsisToolset"
		}
		if ($found -lt [NsisToolset]::Minimum) {
			throw "makensis $found at $makensis is older than $([NsisToolset]::Minimum) (CVE-2025-43715, privilege escalation while the installer runs as SYSTEM) - cargo-packager replaced the provisioned NSIS; check NsisToolset.RequiredFiles against its NSIS_REQUIRED_FILES"
		}
		Write-CiLog "makensis $found ($makensis) >= $([NsisToolset]::Minimum)"
	}
}

#endregion
