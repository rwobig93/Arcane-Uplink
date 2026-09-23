<#
.SYNOPSIS
	Per-job session setup for the `windows` GitLab runner (shell executor,
	Windows PowerShell 5.1). Dot-source it from before_script.

.DESCRIPTION
	`. .\scripts\ci\Enter-WindowsCi.ps1` - dot-sourced, so everything it sets
	(ErrorActionPreference, PATH, COREPACK_HOME, the Invoke-CiNative helpers
	from CiCommon.ps1) stays in the job's PowerShell session.
	  1. Line endings: sets core.autocrlf=false / core.eol=lf in the build
	     directory's repo config and re-checks-out every file whose index copy
	     is LF but whose working copy is CRLF (a host autocrlf=true clone),
	     skipping eol=crlf attributes (*.ps1, *.cmd). Fails if any remain -
	     cargo fmt --check (newline_style Unix) and prettier would otherwise
	     fail on every file.
	  2. Removes staged ui/src-tauri/binaries/uplink-agent-* sidecars so no
	     job reuses another job's (possibly other-profile) agent binary.
	  3. pnpm via corepack into a job-local directory (.ci-cache\bin, no
	     global shims on the shared host), pinned to PNPM_MAJOR.
	  4. cargo-deny CARGO_DENY_VERSION: downloaded once into
	     .ci-cache\tools (checksum-verified), prepended to PATH.
	Any failure exits the job with code 1.

.EXAMPLE
	. .\scripts\ci\Enter-WindowsCi.ps1

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Enter-WindowsCi.ps1 (item 11-3)
#>
[CmdletBinding()]
param()

#region Script Execution

try {
	$ErrorActionPreference = "Stop"
	$ProgressPreference = "SilentlyContinue"
	. (Join-Path $PSScriptRoot "CiCommon.ps1")
	$ciRepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	Set-Location $ciRepoRoot
	$ciCacheDir = Join-Path $ciRepoRoot ".ci-cache"
	New-Item -ItemType Directory -Path $ciCacheDir -Force | Out-Null

	[LineEndings]::Repair()
	[WindowsJob]::CleanSidecars($ciRepoRoot)
	[WindowsJob]::EnablePnpm($ciCacheDir, $(if ($env:PNPM_MAJOR) { $env:PNPM_MAJOR } else { "10" }))
	[WindowsJob]::EnsureCargoDeny($ciCacheDir, $(if ($env:CARGO_DENY_VERSION) { $env:CARGO_DENY_VERSION } else { "0.20.2" }))
	Write-CiLog "windows job session ready" -Level Success
	$global:LASTEXITCODE = 0
}
catch {
	Write-Host "ERROR: Enter-WindowsCi failed: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}

#endregion

#region Classes

# Belt-and-braces since item 13-1: `.gitattributes` now pins `text eol=lf` on
# every source/config type the toolchain requires, so a fresh clone no longer
# drifts. This class is kept to cover types the attributes do not yet name.
class LineEndings {
	# Files git stores as LF but the working tree holds as CRLF, excluding
	# paths whose attributes ask for CRLF.
	static [string[]] FindCrlfDrift() {
		$listing = Get-CiNativeOutput git -c core.quotepath=off ls-files --eol
		$drift = [System.Collections.Generic.List[string]]::new()
		# Each line is "i/<eol> w/<eol> attr/<attrs, may contain spaces><TAB><path>".
		foreach ($line in ($listing -split "`n")) {
			$tab = $line.IndexOf("`t")
			if ($tab -lt 0) {
				continue
			}
			$meta = $line.Substring(0, $tab)
			$path = $line.Substring($tab + 1)
			if ($meta -notmatch '^i/(\S*)\s+w/(\S*)\s+attr/(.*)$') {
				continue
			}
			$index = $Matches[1]
			$work = $Matches[2]
			$attr = $Matches[3]
			if ($index -eq "lf" -and $work -eq "crlf" -and $attr -notmatch "eol=crlf") {
				if ($path.StartsWith('"')) {
					throw "line endings: git quoted path $path - rename it or extend LineEndings"
				}
				$drift.Add($path)
			}
		}
		return $drift.ToArray()
	}

	static [void] Repair() {
		Invoke-CiNative git config core.autocrlf false
		Invoke-CiNative git config core.eol lf
		$drift = [LineEndings]::FindCrlfDrift()
		if ($drift.Count -eq 0) {
			Write-CiLog "line endings: working tree matches the index (LF)" -Level Debug
			return
		}
		Write-CiLog "line endings: $($drift.Count) file(s) checked out as CRLF (e.g. $($drift[0])) - re-checking out with autocrlf=false"
		# checkout-index skips entries whose stat still matches the index even
		# with --force, so the drifted files are removed first.
		foreach ($path in $drift) {
			Remove-Item -LiteralPath $path -Force
		}
		Invoke-CiNative git checkout-index --all --force
		# The index still carries the CRLF-era stat data, so `git status`
		# would list every repaired file as modified; re-adding refreshes it.
		# Content is unchanged, so nothing may end up staged.
		Invoke-CiNative git add --update
		Invoke-CiNative git diff --cached --quiet
		$remaining = [LineEndings]::FindCrlfDrift()
		if ($remaining.Count -gt 0) {
			throw "line endings: $($remaining.Count) file(s) still CRLF after re-checkout, e.g. $($remaining[0])"
		}
		Write-CiLog "line endings: repaired" -Level Success
	}
}

class WindowsJob {
	static [void] CleanSidecars([string]$RepoRoot) {
		$binaries = Join-Path $RepoRoot "ui\src-tauri\binaries"
		if (Test-Path $binaries) {
			Get-ChildItem -Path $binaries -Filter "uplink-agent-*" -File | Remove-Item -Force
		}
	}

	static [void] EnablePnpm([string]$CacheDir, [string]$PnpmMajor) {
		$bin = Join-Path $CacheDir "bin"
		New-Item -ItemType Directory -Path $bin -Force | Out-Null
		$env:COREPACK_HOME = Join-Path $CacheDir "corepack"
		$env:COREPACK_ENABLE_DOWNLOAD_PROMPT = "0"
		Invoke-CiNative corepack enable --install-directory $bin pnpm
		if (($env:Path -split ";") -notcontains $bin) {
			$env:Path = "$bin;$env:Path"
		}
		Invoke-CiNative corepack prepare "pnpm@$PnpmMajor" --activate
		$pnpmCmd = Join-Path $bin "pnpm.cmd"
		if (-not (Test-Path $pnpmCmd)) {
			throw "corepack did not create $pnpmCmd (xtask spawns pnpm.cmd on Windows)"
		}
		$version = Get-CiNativeOutput $pnpmCmd --version
		if (-not $version.StartsWith("$PnpmMajor.")) {
			throw "pnpm $version active, expected major $PnpmMajor"
		}
		Write-CiLog "pnpm $version (corepack, $bin)" -Level Debug
	}

	static [void] EnsureCargoDeny([string]$CacheDir, [string]$Version) {
		$name = "cargo-deny-$Version-x86_64-pc-windows-msvc"
		$tools = Join-Path $CacheDir "tools"
		$dir = Join-Path $tools $name
		$exe = Join-Path $dir "cargo-deny.exe"
		if (-not (Test-Path $exe)) {
			New-Item -ItemType Directory -Path $tools -Force | Out-Null
			[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
			$base = "https://github.com/EmbarkStudios/cargo-deny/releases/download/$Version"
			$archive = Join-Path $tools "$name.tar.gz"
			Write-CiLog "downloading cargo-deny $Version"
			Invoke-WebRequest -Uri "$base/$name.tar.gz" -OutFile $archive -UseBasicParsing
			$checksumFile = "$archive.sha256"
			Invoke-WebRequest -Uri "$base/$name.tar.gz.sha256" -OutFile $checksumFile -UseBasicParsing
			$expected = ((Get-Content -Path $checksumFile -Raw).Trim() -split "\s+")[0]
			Remove-Item $checksumFile -Force
			$actual = (Get-FileHash -Path $archive -Algorithm SHA256).Hash
			if ($actual -ne $expected.ToUpperInvariant()) {
				Remove-Item $archive -Force
				throw "cargo-deny archive checksum mismatch: expected $expected, got $actual"
			}
			# System32 bsdtar: a GNU tar earlier on PATH (Git usr\bin) reads "C:" as a remote host.
			Invoke-CiNative (Join-Path $env:SystemRoot "System32\tar.exe") -xzf $archive -C $tools
			Remove-Item $archive -Force
			if (-not (Test-Path $exe)) {
				throw "cargo-deny.exe missing after extracting $name.tar.gz"
			}
		}
		if (($env:Path -split ";") -notcontains $dir) {
			$env:Path = "$dir;$env:Path"
		}
		$reported = Get-CiNativeOutput $exe --version
		if ($reported -notmatch [regex]::Escape($Version)) {
			throw "cargo-deny reports '$reported', expected $Version"
		}
		Write-CiLog $reported -Level Debug
	}
}

#endregion
