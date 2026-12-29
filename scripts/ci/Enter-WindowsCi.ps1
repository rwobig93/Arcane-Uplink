<#
.SYNOPSIS
	Per-job session setup for the `windows` GitLab runner (shell executor,
	Windows PowerShell 5.1). Dot-source it from before_script.

.DESCRIPTION
	`. .\scripts\ci\Enter-WindowsCi.ps1` - dot-sourced, so everything it sets
	(ErrorActionPreference, PATH, the Invoke-CiNative helpers
	from CiCommon.ps1) stays in the job's PowerShell session.
	  1. Line endings: sets core.autocrlf=false / core.eol=lf in the build
	     directory's repo config and re-checks-out every file whose index copy
	     is LF but whose working copy is CRLF (a host autocrlf=true clone),
	     skipping eol=crlf attributes (*.ps1, *.cmd). Fails if any remain -
	     cargo fmt --check (newline_style Unix) would otherwise
	     fail on every file.
	  2. cargo-deny: the release archive is downloaded once into
	     .ci-cache\tools, checked against the SHA-256 pinned here and
	     extracted again in every job, then prepended to PATH.
	Any failure exits the job with code 1.

.EXAMPLE
	. .\scripts\ci\Enter-WindowsCi.ps1

.NOTES
	Author: Rick Wobig
	Source: scripts/ci/Enter-WindowsCi.ps1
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
	# Version and SHA-256 of its x86_64-pc-windows-msvc.tar.gz change together.
	[WindowsJob]::EnsureCargoDeny($ciCacheDir, "0.20.2", "975a22143262fd27476d19ee00c7af67978426e40e1dee94eed6bbade1cf87dc")
	Write-CiLog "windows job session ready" -Level Success
	$global:LASTEXITCODE = 0
}
catch {
	Write-Host "ERROR: Enter-WindowsCi failed: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}

#endregion

#region Classes

# Belt-and-braces: `.gitattributes` now pins `text eol=lf` on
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
	static [void] EnsureCargoDeny([string]$CacheDir, [string]$Version, [string]$Sha256) {
		$name = "cargo-deny-$Version-x86_64-pc-windows-msvc"
		$tools = Join-Path $CacheDir "tools"
		$dir = Join-Path $tools $name
		$exe = Join-Path $dir "cargo-deny.exe"
		$archive = Join-Path $tools "$name.tar.gz"
		if (-not (Test-Path $archive)) {
			New-Item -ItemType Directory -Path $tools -Force | Out-Null
			[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
			Write-CiLog "downloading cargo-deny $Version"
			Invoke-WebRequest -Uri "https://github.com/EmbarkStudios/cargo-deny/releases/download/$Version/$name.tar.gz" -OutFile $archive -UseBasicParsing
		}
		# The cache outlives the job, so what it holds is checked every time.
		$actual = (Get-FileHash -Path $archive -Algorithm SHA256).Hash
		if ($actual -ne $Sha256) {
			Remove-Item $archive -Force
			throw "cargo-deny archive checksum mismatch: expected $Sha256, got $actual"
		}
		# System32 bsdtar: a GNU tar earlier on PATH (Git usr\bin) reads "C:" as a remote host.
		Invoke-CiNative (Join-Path $env:SystemRoot "System32\tar.exe") -xzf $archive -C $tools
		if (-not (Test-Path $exe)) {
			throw "cargo-deny.exe missing after extracting $name.tar.gz"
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
