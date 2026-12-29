<#
.SYNOPSIS
	Pester spec for the cargo-deny check of scripts/ci/Enter-WindowsCi.ps1.
	Works on a throw-away cache under %TEMP% and needs no network.

.DESCRIPTION
	Written against Windows PowerShell's built-in Pester 3.x syntax, like
	scripts/perf/tests. Run with:
	powershell -NoProfile -Command "Invoke-Pester scripts/ci/tests"

	Only the classes are loaded: the script body would change the checkout.
#>

$ErrorActionPreference = "Stop"

$ciDir = Split-Path -Parent $PSScriptRoot
. (Join-Path $ciDir "CiCommon.ps1")
$source = Get-Content -Path (Join-Path $ciDir "Enter-WindowsCi.ps1") -Raw
$classes = [regex]::Match($source, "(?s)#region Classes\r?\n(.*?)#endregion").Groups[1].Value
. ([scriptblock]::Create($classes))

$version = "9.9.9"
$name = "cargo-deny-$version-x86_64-pc-windows-msvc"
$root = Join-Path ([IO.Path]::GetTempPath()) ("uplink-ci-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
$cache = Join-Path $root "cache"
$tools = Join-Path $cache "tools"
$archive = Join-Path $tools "$name.tar.gz"
$exe = Join-Path (Join-Path $tools $name) "cargo-deny.exe"
$pathBefore = $env:Path

# A stand-in release archive whose program only reports the version.
$build = Join-Path $root "build"
New-Item -ItemType Directory -Path (Join-Path $build $name) -Force | Out-Null
Add-Type -OutputType ConsoleApplication -OutputAssembly (Join-Path (Join-Path $build $name) "cargo-deny.exe") -TypeDefinition @"
public static class FakeCargoDeny {
	public static void Main() { System.Console.WriteLine("cargo-deny $version"); }
}
"@
$release = Join-Path $root "release.tar.gz"
Invoke-CiNative (Join-Path $env:SystemRoot "System32\tar.exe") -czf $release -C $build $name
$pinned = (Get-FileHash -Path $release -Algorithm SHA256).Hash.ToLowerInvariant()

try {
	Describe "cargo-deny from the CI cache" {
		BeforeEach {
			if (Test-Path $cache) { Remove-Item -LiteralPath $cache -Recurse -Force }
			New-Item -ItemType Directory -Path $tools -Force | Out-Null
			Copy-Item -LiteralPath $release -Destination $archive
		}

		It "uses a stored archive that matches the pinned hash" {
			[WindowsJob]::EnsureCargoDeny($cache, $version, $pinned)
			(Test-Path $exe) | Should Be $true
		}

		It "refuses and removes a stored archive with another hash" {
			[IO.File]::AppendAllText($archive, "changed")
			{ [WindowsJob]::EnsureCargoDeny($cache, $version, $pinned) } | Should Throw "checksum mismatch"
			(Test-Path $archive) | Should Be $false
			(Test-Path $exe) | Should Be $false
		}

		It "replaces a program changed in the cache" {
			[WindowsJob]::EnsureCargoDeny($cache, $version, $pinned)
			[IO.File]::WriteAllText($exe, "changed")
			[WindowsJob]::EnsureCargoDeny($cache, $version, $pinned)
			(Get-FileHash -Path $exe).Hash | Should Be (Get-FileHash -Path (Join-Path (Join-Path $build $name) "cargo-deny.exe")).Hash
		}
	}
}
finally {
	$env:Path = $pathBefore
	Remove-Item -LiteralPath $root -Recurse -Force
}
