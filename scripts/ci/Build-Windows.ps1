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
	     uplink-agent, stage the PawnIO payload (official installer and the
	     two signed modules, each pinned by SHA-256, plus the notices in
	     packaging/windows/pawnio) into target\pawnio-stage, then
	     `cargo packager --formats nsis` with the
	     [package.metadata.packager] config of crates/uplink-app/Cargo.toml
	     (custom template packaging/windows/installer.nsi, which reads the
	     payload through UPLINK_PAWNIO_DIR and fails without it).
	  4. Exactly one target/release/packager/*-setup.exe carrying the version
	     -> dist/arcane-uplink_<V>_windows_x86_64-setup.exe.
	  5. `cargo xtask checksums dist` (before release:sign adds the .sig).
	  6. Fails if the NSIS toolset makensis ran from no longer matches
	     scripts/ci/nsis-3.13.sha256, or if makensis is older than 3.11
	     (CVE-2025-43715: local privilege escalation while the installer runs
	     as SYSTEM, which the in-app updater does).
	This job runs repo code (build.rs) on a shared shell host, so it never
	receives the updater signing key. MR jobs share that host, so the NSIS
	toolset is verified file by file against the manifest before and after
	every packaging run and re-provisioned from the pinned archives on any
	mismatch.

.PARAMETER DistDir
	Output directory, relative to the repo root.

.PARAMETER Action
	Build (default) builds and packages. VerifyNsis only checks the
	provisioned NSIS toolset against the manifest and exits non-zero listing
	every mismatch (changes nothing). WriteNsisManifest downloads the pinned
	NSIS archives and rewrites scripts/ci/nsis-3.13.sha256 - run it after
	changing a pinned URL or hash.

.EXAMPLE
	.\scripts\ci\Build-Windows.ps1 -DistDir dist

.EXAMPLE
	.\scripts\ci\Build-Windows.ps1 -Action VerifyNsis

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Build-Windows.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$DistDir = "dist",

	[Parameter(Mandatory = $false)]
	[ValidateSet("Build", "VerifyNsis", "WriteNsisManifest")]
	[string]$Action = "Build"
)

#region Script Execution

try {
	$ErrorActionPreference = "Stop"
	. (Join-Path $PSScriptRoot "CiCommon.ps1")
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	Set-Location $repoRoot

	if ($Action -ne "Build") {
		$nsis = [NsisToolset]::new([NsisToolset]::DefaultRoot(), (Join-Path $repoRoot "target\nsis-download"), [NsisToolset]::DefaultManifest($PSScriptRoot))
		if ($Action -eq "WriteNsisManifest") {
			$nsis.WriteManifest()
			Exit 0
		}
		$problems = $nsis.Problems()
		if ($problems.Count -gt 0) {
			Write-CiLog "NSIS at $($nsis.Root) does not match $($nsis.ManifestPath): $($problems -join '; ')" -Level Failure
			Exit 1
		}
		Write-CiLog "NSIS $($nsis.InstalledVersion()) at $($nsis.Root) matches $($nsis.ManifestPath)" -Level Success
		Exit 0
	}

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
	[PawnIoPayload]$PawnIo

	WindowsBuild([string]$RepoRoot, [string]$Dist) {
		$this.RepoRoot = $RepoRoot
		$this.Dist = $Dist
		$this.Nsis = [NsisToolset]::new([NsisToolset]::DefaultRoot(), (Join-Path $RepoRoot "target\nsis-download"), [NsisToolset]::DefaultManifest((Join-Path $RepoRoot "scripts\ci")))
		$this.PawnIo = [PawnIoPayload]::new($RepoRoot)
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
		$this.Nsis.AssertIntact()
		$this.Collect()
		Invoke-CiNative cargo xtask checksums $this.Dist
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
		# Same inputs give the same binaries: build paths are remapped and embedded
		# timestamps follow the commit (see docs/development/building.md).
		$env:SOURCE_DATE_EPOCH = Get-CiNativeOutput git log -1 --format=%ct
		$env:RUSTFLAGS = "$env:RUSTFLAGS --remap-path-prefix=$($this.RepoRoot)=/src".Trim()
		Invoke-CiNative cargo build --release --locked -p uplink-app -p uplink-agent --features uplink-agent/https-checks
		$this.AssertNoDevMarkers()
		$this.PawnIo.Stage()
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

	# Scans the unpackaged release binaries (the NSIS payload is compressed) for
	# the strings in release-markers.txt.
	[void] AssertNoDevMarkers() {
		$markers = @(Get-Content (Join-Path $this.RepoRoot "scripts\ci\release-markers.txt") | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith("#") })
		$offenders = @()
		foreach ($name in "uplink-ui.exe", "uplink-agent.exe") {
			$path = Join-Path $this.RepoRoot "target\release\$name"
			if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
				throw "release guard cannot scan ${name}: $path was not built"
			}
			# Code page 28591 is Latin-1; [Text.Encoding]::Latin1 does not exist in Windows PowerShell 5.1.
			$text = [System.Text.Encoding]::GetEncoding(28591).GetString([System.IO.File]::ReadAllBytes($path))
			foreach ($marker in $markers) {
				if ($text.Contains($marker)) {
					$offenders += "$name contains $marker"
				}
			}
		}
		if ($offenders.Count -gt 0) {
			throw "release guard failed: $($offenders -join '; ')"
		}
	}

	# Applies artifact-size-ceilings.txt (first matching glob wins, @total caps
	# the directory) to the dist directory.
	[void] AssertSizes() {
		$rules = @(Get-Content (Join-Path $this.RepoRoot "scripts\ci\artifact-size-ceilings.txt") | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith("#") } | ForEach-Object {
			$parts = $_ -split "\s+"
			[pscustomobject]@{ Glob = $parts[0]; Limit = [int64]$parts[1] }
		})
		$problems = @()
		$total = 0
		foreach ($file in Get-ChildItem -Path $this.Dist -File) {
			$total += $file.Length
			$rule = $rules | Where-Object { $_.Glob -ne "@total" -and $file.Name -like $_.Glob } | Select-Object -First 1
			if (-not $rule) {
				$problems += "$($file.Name) has no size ceiling"
			}
			elseif ($file.Length -gt $rule.Limit) {
				$problems += "$($file.Name) is $($file.Length) bytes, over its ceiling of $($rule.Limit)"
			}
		}
		$cap = $rules | Where-Object { $_.Glob -eq "@total" } | Select-Object -First 1
		if ($cap -and $total -gt $cap.Limit) {
			$problems += "dist totals $total bytes, over the ceiling of $($cap.Limit)"
		}
		if ($problems.Count -gt 0) {
			throw "artifact size check failed: $($problems -join '; ')"
		}
	}

	[void] Verify() {
		foreach ($file in @($this.InstallerName(), "$($this.InstallerName()).sha256")) {
			$path = Join-Path $this.Dist $file
			if (-not (Test-Path $path) -or (Get-Item $path).Length -eq 0) {
				throw "expected file missing or empty: $path"
			}
		}
		Get-ChildItem -Path $this.Dist -File | ForEach-Object { Write-CiLog "dist: $($_.Name) ($($_.Length) bytes)" -Level Debug }
		$this.AssertSizes()
		Write-CiLog "Windows artifacts ready in $($this.Dist)" -Level Success
	}
}

# Payload of the optional CPU temperature component: the unmodified official
# PawnIO installer and the two signed modules the agent loads, each pinned by
# SHA-256 (the installer digest matches the one GitHub and the winget manifest
# publish for the release). The module digests must equal
# CpuModule::sha256_hex in
# crates/uplink-collectors/src/resources/windows/cpu_die_temp.rs, or the agent
# refuses the shipped blobs. Stage() fills StageDir and points
# UPLINK_PAWNIO_DIR at it for makensis; nothing here runs the installer.
class PawnIoPayload {
	static [string]$SetupUrl = "https://github.com/namazso/PawnIO.Setup/releases/download/2.2.0/PawnIO_setup.exe"
	static [string]$SetupSha256 = "1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032"
	static [string]$ModulesUrl = "https://github.com/namazso/PawnIO.Modules/releases/download/0.2.12/release_0_2_12.zip"
	static [string]$ModulesSha256 = "09698897CE19B92F1043A2E322CFCF0B1FE823E0B576971B178A65244FB0AF9D"
	static [hashtable]$Modules = @{
		"IntelMSR.bin"    = "30A5A302283DE1E080DFEE99E686ECA91D7E53E911095CB91A320FB961F1CE12"
		"AMDFamily17.bin" = "DAE74615761B78BDF064DFB3E136252DDCC6FC727D88F14738D0E5800D427A91"
	}
	static [string[]]$Notices = @("NOTICE.txt", "GPL-2.0.txt", "LGPL-2.1.txt")

	[string]$DownloadDir
	[string]$StageDir
	[string]$NoticeDir

	PawnIoPayload([string]$RepoRoot) {
		$this.DownloadDir = Join-Path $RepoRoot "target\pawnio-download"
		$this.StageDir = Join-Path $RepoRoot "target\pawnio-stage"
		$this.NoticeDir = Join-Path $RepoRoot "packaging\windows\pawnio"
	}

	[void] Stage() {
		foreach ($path in @($this.DownloadDir, $this.StageDir)) {
			if (Test-Path -LiteralPath $path) {
				Remove-Item -LiteralPath $path -Recurse -Force
			}
			New-Item -ItemType Directory -Path $path -Force | Out-Null
		}
		$setup = [PawnIoPayload]::Fetch([PawnIoPayload]::SetupUrl, (Join-Path $this.DownloadDir "PawnIO_setup.exe"), [PawnIoPayload]::SetupSha256)
		Copy-Item -LiteralPath $setup -Destination (Join-Path $this.StageDir "PawnIO_setup.exe") -Force

		$zip = [PawnIoPayload]::Fetch([PawnIoPayload]::ModulesUrl, (Join-Path $this.DownloadDir "modules.zip"), [PawnIoPayload]::ModulesSha256)
		$extracted = Join-Path $this.DownloadDir "modules"
		Expand-Archive -LiteralPath $zip -DestinationPath $extracted -Force
		foreach ($name in [PawnIoPayload]::Modules.Keys) {
			$module = Join-Path $extracted $name
			if (-not (Test-Path -LiteralPath $module -PathType Leaf)) {
				throw "$name missing from $([PawnIoPayload]::ModulesUrl)"
			}
			[PawnIoPayload]::AssertSha256($module, [PawnIoPayload]::Modules[$name])
			Copy-Item -LiteralPath $module -Destination (Join-Path $this.StageDir $name) -Force
		}

		foreach ($name in [PawnIoPayload]::Notices) {
			Copy-Item -LiteralPath (Join-Path $this.NoticeDir $name) -Destination (Join-Path $this.StageDir $name) -Force
		}
		$env:UPLINK_PAWNIO_DIR = $this.StageDir
		Write-CiLog "staged PawnIO payload in $($this.StageDir)"
	}

	static [string] Fetch([string]$Url, [string]$Path, [string]$Sha256) {
		Invoke-WebRequest -Uri $Url -OutFile $Path -UseBasicParsing
		[PawnIoPayload]::AssertSha256($Path, $Sha256)
		return $Path
	}

	# An empty pin fails loudly rather than shipping an unverified file.
	static [void] AssertSha256([string]$Path, [string]$Sha256) {
		if ([string]::IsNullOrWhiteSpace($Sha256)) {
			throw "no SHA-256 pinned for $Path"
		}
		$actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
		if ($actual -ne $Sha256) {
			throw "SHA-256 mismatch for $Path - expected $Sha256, got $actual"
		}
	}
}

# cargo-packager 0.11.8 (src/package/nsis/mod.rs) runs
# <cache_dir>\.cargo-packager\NSIS\makensis.exe, cache_dir being
# %LOCALAPPDATA%. It only downloads that directory when it is missing or lacks
# one of its required files, and then fetches NSIS 3.09, which is older than
# the 3.11 floor. Ensure() therefore provisions a pinned newer NSIS plus the
# two plugins cargo-packager expects (the nsis_tauri_utils build must match its
# SHA-1 check). The directory outlives the job on a shell host that MR jobs
# share, so every file is checked against the manifest
# (scripts/ci/nsis-3.13.sha256: every file of the pinned NSIS zip plus both
# plugins) before makensis runs, re-provisioned from the pinned archives on
# any mismatch, and checked again after packaging (AssertIntact()).
class NsisToolset {
	static [version]$Minimum = [version]"3.11"
	# NSIS 3.13 as republished by tauri-apps/binary-releases, pinned by SHA-256.
	static [string]$NsisUrl = "https://github.com/tauri-apps/binary-releases/releases/download/nsis-3.13/nsis-3.13.zip"
	static [string]$NsisSha256 = "BA63DFFC4410EE89193E1CB5A41989991BD77C61068DA17E3156D136B7B0B3D8"
	static [string]$NsisFolder = "nsis-3.13"
	static [string]$AppIdUrl = "https://github.com/tauri-apps/binary-releases/releases/download/nsis-plugins-v0/NSIS-ApplicationID.zip"
	static [string]$AppIdSha256 = "1C2772B0EDFB0F96A7524734D6C8FAC1FC011F26221FAF88F3ED2C950F0C06C0"
	# SHA-1 53A7CFAEB6A4A9653D6D5FBFF02A3C3B8720130A, as pinned by cargo-packager 0.11.8.
	static [string]$UtilsUrl = "https://github.com/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.2.1/nsis_tauri_utils.dll"
	static [string]$UtilsSha256 = "0EED48313A7F904D7CC1977B70000AB3F11F18CADC8E6A69B807D288CA71F9DB"
	# cargo-packager's NSIS_REQUIRED_FILES; the manifest must cover each one.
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
	static [int]$ListLimit = 8

	[string]$Root
	[string]$Downloads
	[string]$ManifestPath

	# Where the files really live. Equals Root except when Root sits under
	# %windir% (the LocalSystem profile): makensis is 32-bit, so WOW64 file
	# system redirection would send its System32 accesses to SysWOW64. Then
	# Store is a locked-down directory outside %windir% and Root (plus its
	# SysWOW64 twin) are junctions to it.
	[string]$Store
	[string[]]$StoreSids = @("S-1-5-18", "S-1-5-32-544")

	NsisToolset([string]$Root, [string]$Downloads, [string]$ManifestPath) {
		$this.Root = $Root
		$this.Downloads = $Downloads
		$this.ManifestPath = $ManifestPath
		$this.Store = $Root
		if ([NsisToolset]::IsUnderWindir($Root, $env:windir)) {
			$this.Store = Join-Path $env:ProgramData "arcane-uplink-ci\cargo-packager\NSIS"
		}
	}

	static [string] DefaultRoot() {
		return Join-Path ([Environment]::GetFolderPath("LocalApplicationData")) ".cargo-packager\NSIS"
	}

	static [string] DefaultManifest([string]$ScriptDir) {
		return Join-Path $ScriptDir "$([NsisToolset]::NsisFolder).sha256"
	}

	static [bool] IsUnderWindir([string]$Path, [string]$Windir) {
		if ([string]::IsNullOrWhiteSpace($Path) -or [string]::IsNullOrWhiteSpace($Windir)) {
			return $false
		}
		$full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\') + '\'
		$base = [System.IO.Path]::GetFullPath($Windir).TrimEnd('\') + '\'
		return $full.StartsWith($base, [System.StringComparison]::OrdinalIgnoreCase)
	}

	static [bool] IsReparsePoint([System.IO.FileSystemInfo]$Item) {
		return ($Item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
	}

	# "<label>: a, b, c (+N more)" - keeps a badly damaged toolset from
	# flooding the job log.
	static [string] Summarise([string]$Label, [string[]]$Items) {
		$shown = @($Items | Select-Object -First ([NsisToolset]::ListLimit))
		$text = "${Label}: $($shown -join ', ')"
		if ($Items.Count -gt $shown.Count) {
			$text += " (+$($Items.Count - $shown.Count) more)"
		}
		return $text
	}

	# Deletes a directory; a junction is unlinked without touching its
	# target (Remove-Item -Recurse in Windows PowerShell 5.1 would empty it).
	static [void] RemoveDirectory([string]$Path) {
		$item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
		if ($null -eq $item) {
			return
		}
		if ([NsisToolset]::IsReparsePoint($item)) {
			[System.IO.Directory]::Delete($Path, $false)
		}
		else {
			Remove-Item -LiteralPath $Path -Recurse -Force
		}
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

	[bool] IsLinkToStore([string]$Link) {
		$item = Get-Item -LiteralPath $Link -Force -ErrorAction SilentlyContinue
		return $null -ne $item -and [NsisToolset]::IsReparsePoint($item) -and $item.Target -contains $this.Store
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
			if ($this.IsLinkToStore($link)) {
				continue
			}
			[NsisToolset]::RemoveDirectory($link)
			New-Item -ItemType Directory -Path (Split-Path -Parent $link) -Force | Out-Null
			New-Item -ItemType Junction -Path $link -Target $this.Store | Out-Null
			Write-CiLog "junction $link -> $($this.Store)"
		}
	}

	[string] MakeNsis() {
		return Join-Path $this.Root "makensis.exe"
	}

	# Relative path (backslashes, case-insensitive keys) -> lowercase SHA-256
	# of every file the toolset must hold. Throws on a malformed manifest or
	# one that misses a file cargo-packager requires: re-provisioning cannot
	# fix either.
	[hashtable] ReadManifest() {
		if (-not (Test-Path -LiteralPath $this.ManifestPath -PathType Leaf)) {
			throw "NSIS manifest $($this.ManifestPath) not found"
		}
		$entries = @{}
		$lineNumber = 0
		foreach ($line in [System.IO.File]::ReadAllLines($this.ManifestPath)) {
			$lineNumber++
			$text = $line.Trim()
			if ($text -eq "" -or $text.StartsWith("#")) {
				continue
			}
			$match = [regex]::Match($text, "^([0-9a-f]{64}) [ *](.+)$")
			if (-not $match.Success) {
				throw "$($this.ManifestPath):${lineNumber}: expected '<lowercase sha256>  <relative path>'"
			}
			$relative = $match.Groups[2].Value.Replace("/", "\")
			if ($relative.StartsWith("\") -or $relative.Contains(":") -or $relative -match "(^|\\)\.\.?(\\|$)") {
				throw "$($this.ManifestPath):${lineNumber}: path '$relative' must be relative and normalised"
			}
			if ($entries.ContainsKey($relative)) {
				throw "$($this.ManifestPath):${lineNumber}: '$relative' listed twice"
			}
			$entries[$relative] = $match.Groups[1].Value
		}
		$uncovered = @([NsisToolset]::RequiredFiles | Where-Object { -not $entries.ContainsKey($_) })
		if ($uncovered.Count -gt 0) {
			throw "NSIS manifest $($this.ManifestPath) lacks files cargo-packager requires: $($uncovered -join ', ')"
		}
		return $entries
	}

	# Root (and its SysWOW64 twin) must resolve to Store: a re-pointed
	# junction would make makensis run files the manifest check never saw.
	[string[]] LinkProblems() {
		$problems = [System.Collections.Generic.List[string]]::new()
		if ($this.Store -eq $this.Root) {
			$item = Get-Item -LiteralPath $this.Root -Force -ErrorAction SilentlyContinue
			if ($null -ne $item -and [NsisToolset]::IsReparsePoint($item)) {
				$problems.Add("$($this.Root) is a reparse point")
			}
		}
		else {
			foreach ($link in $this.LinkPaths()) {
				if (-not $this.IsLinkToStore($link)) {
					$problems.Add("$link is not a junction to $($this.Store)")
				}
			}
		}
		return $problems.ToArray()
	}

	# Every difference between Store and the manifest: missing and changed
	# files, unexpected files (a stray DLL beside makensis.exe would be loaded
	# by it) and reparse points (could redirect a checked path later).
	[string[]] ManifestProblems() {
		$problems = [System.Collections.Generic.List[string]]::new()
		$expected = $this.ReadManifest()
		$storeItem = Get-Item -LiteralPath $this.Store -Force -ErrorAction SilentlyContinue
		if ($null -eq $storeItem -or -not $storeItem.PSIsContainer) {
			$problems.Add("$($this.Store) does not exist")
			return $problems.ToArray()
		}
		if ([NsisToolset]::IsReparsePoint($storeItem)) {
			$problems.Add("$($this.Store) is a reparse point")
			return $problems.ToArray()
		}
		$prefix = $storeItem.FullName.TrimEnd('\').Length + 1
		$seen = @{}
		$changed = [System.Collections.Generic.List[string]]::new()
		$unexpected = [System.Collections.Generic.List[string]]::new()
		$links = [System.Collections.Generic.List[string]]::new()
		foreach ($item in @(Get-ChildItem -LiteralPath $storeItem.FullName -Recurse -Force)) {
			$relative = $item.FullName.Substring($prefix)
			if ([NsisToolset]::IsReparsePoint($item)) {
				$links.Add($relative)
				continue
			}
			if ($item.PSIsContainer) {
				continue
			}
			if (-not $expected.ContainsKey($relative)) {
				$unexpected.Add($relative)
				continue
			}
			$seen[$relative] = $true
			if ((Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash -ne $expected[$relative]) {
				$changed.Add($relative)
			}
		}
		$missing = @($expected.Keys | Where-Object { -not $seen.ContainsKey($_) } | Sort-Object)
		if ($missing.Count -gt 0) {
			$problems.Add([NsisToolset]::Summarise("missing files", $missing))
		}
		if ($changed.Count -gt 0) {
			$problems.Add([NsisToolset]::Summarise("files differing from the manifest", $changed.ToArray()))
		}
		if ($unexpected.Count -gt 0) {
			$problems.Add([NsisToolset]::Summarise("files not in the manifest", $unexpected.ToArray()))
		}
		if ($links.Count -gt 0) {
			$problems.Add([NsisToolset]::Summarise("reparse points", $links.ToArray()))
		}
		return $problems.ToArray()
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

	[string[]] VersionProblems() {
		$reported = $this.ReadVersionText()
		$found = $this.InstalledVersion()
		if ($null -eq $found) {
			return @("makensis /VERSION unreadable, output: '$reported'")
		}
		if ($found -lt [NsisToolset]::Minimum) {
			return @("makensis $found is older than $([NsisToolset]::Minimum)")
		}
		return @()
	}

	# Every reason the toolset at Root is unusable; empty when it is usable.
	# makensis.exe only runs (version check) once every file matched.
	[string[]] Problems() {
		$problems = @($this.LinkProblems()) + @($this.ManifestProblems())
		if ($problems.Count -gt 0) {
			return $problems
		}
		return @($this.VersionProblems())
	}

	[void] Ensure() {
		$this.LinkRedirects()
		$problems = $this.Problems()
		if ($problems.Count -eq 0) {
			Write-CiLog "NSIS $($this.InstalledVersion()) at $($this.Root) matches $($this.ManifestPath)"
			return
		}
		Write-CiLog "provisioning NSIS for cargo-packager at $($this.Root) ($($problems -join '; '))"
		$staged = $this.Stage()
		[NsisToolset]::RemoveDirectory($this.Store)
		New-Item -ItemType Directory -Path (Split-Path -Parent $this.Store) -Force | Out-Null
		Move-Item -LiteralPath $staged -Destination $this.Store
		[NsisToolset]::RemoveDirectory($this.Downloads)
		$this.LinkRedirects()

		$problems = $this.Problems()
		if ($problems.Count -gt 0) {
			throw "provisioned NSIS at $($this.Root) is unusable: $($problems -join '; ')"
		}
		Write-CiLog "NSIS $($this.InstalledVersion()) provisioned at $($this.Root)" -Level Success
	}

	# Downloads the pinned archives into Downloads and lays them out the way
	# cargo-packager expects; returns the staged toolset directory.
	[string] Stage() {
		[NsisToolset]::RemoveDirectory($this.Downloads)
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
		return $staged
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

	# Rewrites the manifest from a fresh Stage() of the pinned archives.
	[void] WriteManifest() {
		$staged = $this.Stage()
		$base = (Get-Item -LiteralPath $staged).FullName.TrimEnd('\')
		$entries = [System.Collections.Generic.SortedDictionary[string, string]]::new([System.StringComparer]::Ordinal)
		foreach ($file in @(Get-ChildItem -LiteralPath $base -Recurse -File -Force)) {
			$relative = $file.FullName.Substring($base.Length + 1).Replace("\", "/")
			$entries[$relative] = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
		}
		$lines = [System.Collections.Generic.List[string]]::new()
		$lines.Add("# SHA-256 of every file of the NSIS toolset Build-Windows.ps1 provisions:")
		$lines.Add("# $([NsisToolset]::NsisUrl)")
		$lines.Add("# plus Plugins/x86-unicode/ApplicationID.dll from $([NsisToolset]::AppIdUrl)")
		$lines.Add("# and Plugins/x86-unicode/nsis_tauri_utils.dll from $([NsisToolset]::UtilsUrl)")
		$lines.Add("# Regenerate: .\scripts\ci\Build-Windows.ps1 -Action WriteNsisManifest")
		foreach ($entry in $entries.GetEnumerator()) {
			$lines.Add("$($entry.Value)  $($entry.Key)")
		}
		[System.IO.File]::WriteAllText($this.ManifestPath, (($lines -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))
		[NsisToolset]::RemoveDirectory($this.Downloads)
		$this.ReadManifest() | Out-Null
		Write-CiLog "wrote $($entries.Count) entries to $($this.ManifestPath)" -Level Success
	}

	# After packaging: the toolset makensis ran from must still be the one
	# Ensure() verified, or the installer may carry tampered stubs/plugins.
	[void] AssertIntact() {
		$problems = @($this.LinkProblems()) + @($this.ManifestProblems())
		if ($problems.Count -gt 0) {
			throw "NSIS toolset at $($this.Root) changed while packaging - not collecting the installer: $($problems -join '; ')"
		}
		$makensis = $this.MakeNsis()
		$found = $this.InstalledVersion()
		if ($null -eq $found) {
			throw "makensis.exe missing or unreadable at $makensis - cargo-packager's NSIS location changed; update NsisToolset"
		}
		if ($found -lt [NsisToolset]::Minimum) {
			throw "makensis $found at $makensis is older than $([NsisToolset]::Minimum) (CVE-2025-43715, privilege escalation while the installer runs as SYSTEM) - cargo-packager replaced the provisioned NSIS; check NsisToolset.RequiredFiles against its NSIS_REQUIRED_FILES"
		}
		Write-CiLog "makensis $found ($makensis) >= $([NsisToolset]::Minimum), toolset matches $($this.ManifestPath)"
	}
}

#endregion
