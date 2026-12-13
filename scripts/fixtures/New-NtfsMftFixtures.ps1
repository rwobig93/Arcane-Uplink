<#
.SYNOPSIS
	Creates the synthetic NTFS volumes behind the MFT parser fixtures and
	captures their raw `$MFT` records plus the walker's per-folder totals
	into crates/uplink-osops/tests/fixtures/mft/.

.DESCRIPTION
	For each record size (1 KiB and 4 KiB) this script:

	1. Creates a small dynamic VHDX with diskpart (`create vdisk`, so Hyper-V
	   is not needed), attaches it, partitions it and formats it NTFS
	   (`format /L` for 4 KiB records).
	2. Populates the scenarios the parser must handle: a deep tree, a folder
	   with 10,000 files, hard links across folders, an alternate data
	   stream, a sparse file, an NTFS-compressed file, a WOF-compressed file
	   (`compact /exe`), a junction, a symlink, a volume mount point, a file
	   with enough hard links to need an `$ATTRIBUTE_LIST`, a name with an
	   unpaired surrogate and a deleted file whose record is free.
	3. Runs `cargo run -p uplink-osops --example mft_capture -- <letter>
	   <out>`, which writes `<out>.mft` (raw records) and `<out>.json`
	   (expected folder totals from the walker over the same volume).
	4. Detaches and deletes the VHDX.

	Only the synthetic volume is ever captured, never a real user volume.
	Needs an elevated console (diskpart, raw volume reads, symlinks).

.PARAMETER OutDir
	Where the fixtures go. Default crates/uplink-osops/tests/fixtures/mft.

.PARAMETER DriveLetter
	A free drive letter for the fixture volume. Default R.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/fixtures/New-NtfsMftFixtures.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/fixtures/New-NtfsMftFixtures.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$OutDir,

	[Parameter(Mandatory = $false)]
	[ValidatePattern("^[D-Zd-z]$")]
	[string]$DriveLetter = "R"
)

#region Script Execution

try {
	$startTime = Get-Date
	$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
	if (-not $OutDir) {
		$OutDir = Join-Path $repoRoot "crates\uplink-osops\tests\fixtures\mft"
	}
	if (-not [FixtureHost]::IsElevated()) {
		[ScriptControl]::StopOnFailure("run this from an elevated console (diskpart and raw volume reads need administrator rights)")
	}
	if (Test-Path "${DriveLetter}:\") {
		[ScriptControl]::StopOnFailure("drive ${DriveLetter}: is in use; pass a free -DriveLetter")
	}
	New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
	$scratch = Join-Path $repoRoot "temp\ntfs-fixtures"
	New-Item -ItemType Directory -Force -Path $scratch | Out-Null

	foreach ($recordSize in @(1024, 4096)) {
		$vhd = Join-Path $scratch "fixture-$recordSize.vhdx"
		[Logger]::Logger.Log("Creating $vhd ($recordSize-byte records)...", "Cyan")
		if (-not [FixtureVolume]::Create($vhd, $DriveLetter, $recordSize -eq 4096)) {
			[ScriptControl]::StopOnFailure("creating the fixture volume failed")
		}
		try {
			[FixtureScenarios]::Populate("${DriveLetter}:")
			$out = Join-Path $OutDir "fixture-$recordSize"
			[Logger]::Logger.Log("Capturing to $out...", "Cyan")
			Push-Location $repoRoot
			& cargo run -p uplink-osops --example mft_capture -- $DriveLetter $out
			$code = $LASTEXITCODE
			Pop-Location
			if ($code -ne 0) {
				[ScriptControl]::StopOnFailure("mft_capture failed")
			}
		}
		finally {
			[FixtureScenarios]::Cleanup("${DriveLetter}:")
			[FixtureVolume]::Remove($vhd)
		}
	}
	[Logger]::Logger.LogDisplay("Fixtures written to $OutDir", "Green")
	[ScriptControl]::StopExecution($startTime)
}
catch {
	[ScriptControl]::StopOnFailure($PSItem.ToString())
}

#endregion Script Execution

#region Classes

class Logger {
	static [Logger]$Logger = [Logger]::new()

	[void] Log([string]$message, [string]$color) {
		Write-Host $message -ForegroundColor $color
	}

	[void] LogDisplay([string]$message, [string]$color) {
		Write-Host ""
		Write-Host $message -ForegroundColor $color
	}
}

class ScriptControl {
	static [void] StopExecution([datetime]$startTime) {
		$elapsed = [math]::Round(((Get-Date) - $startTime).TotalSeconds, 1)
		[Logger]::Logger.LogDisplay("Completed in ${elapsed}s", "Green")
		Exit 0
	}

	static [void] StopOnFailure([string]$message) {
		[Logger]::Logger.LogDisplay("FAILURE: $message", "Red")
		Exit 1
	}
}

class FixtureHost {
	static [bool] IsElevated() {
		$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
		$principal = [Security.Principal.WindowsPrincipal]::new($identity)
		return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
	}
}

class FixtureVolume {
	static [bool] RunDiskpart([string[]]$lines) {
		try {
			$script = [System.IO.Path]::GetTempFileName()
			Set-Content -Path $script -Value $lines -Encoding ASCII
			& diskpart /s $script | Out-Null
			$code = $LASTEXITCODE
			Remove-Item $script -Force
			return $code -eq 0
		}
		catch {
			[Logger]::Logger.LogDisplay("FAILURE: $($PSItem.ToString())", "Red")
			return $false
		}
	}

	static [bool] Create([string]$vhd, [string]$letter, [bool]$largeRecords) {
		if (Test-Path $vhd) {
			Remove-Item $vhd -Force
		}
		$created = [FixtureVolume]::RunDiskpart(@(
				"create vdisk file=`"$vhd`" maximum=512 type=expandable",
				"select vdisk file=`"$vhd`"",
				"attach vdisk",
				"create partition primary",
				"assign letter=$letter"
			))
		if (-not $created) {
			return $false
		}
		$arguments = @("${letter}:", "/FS:NTFS", "/Q", "/Y", "/V:UplinkFixture")
		if ($largeRecords) {
			$arguments += "/L"
		}
		& format.com @arguments | Out-Null
		return $LASTEXITCODE -eq 0
	}

	static [void] Remove([string]$vhd) {
		[FixtureVolume]::RunDiskpart(@("select vdisk file=`"$vhd`"", "detach vdisk")) | Out-Null
		Remove-Item $vhd -Force -ErrorAction SilentlyContinue
	}
}

class FixtureScenarios {
	static [void] WriteBytes([string]$path, [int]$size) {
		$parent = Split-Path -Parent $path
		New-Item -ItemType Directory -Force -Path $parent | Out-Null
		[System.IO.File]::WriteAllBytes($path, [byte[]]::new($size))
	}

	static [void] Populate([string]$drive) {
		$deep = "$drive\deep"
		for ($i = 0; $i -lt 30; $i++) {
			$deep = "$deep\level$i"
		}
		[FixtureScenarios]::WriteBytes("$deep\bottom.bin", 70000)

		New-Item -ItemType Directory -Force -Path "$drive\many" | Out-Null
		for ($i = 0; $i -lt 10000; $i++) {
			[System.IO.File]::WriteAllBytes("$drive\many\f$i.txt", [byte[]]::new($i % 3000))
		}

		[FixtureScenarios]::WriteBytes("$drive\links\a\original.bin", 300000)
		New-Item -ItemType Directory -Force -Path "$drive\links\b" | Out-Null
		& cmd /c mklink /H "$drive\links\b\second.bin" "$drive\links\a\original.bin" | Out-Null

		[FixtureScenarios]::WriteBytes("$drive\streams\host.txt", 5000)
		Set-Content -Path "$drive\streams\host.txt" -Stream "extra" -Value ("x" * 50000)

		[FixtureScenarios]::WriteBytes("$drive\sparse\sparse.bin", 0)
		& fsutil sparse setflag "$drive\sparse\sparse.bin" | Out-Null
		& fsutil file seteof "$drive\sparse\sparse.bin" 104857600 | Out-Null

		[FixtureScenarios]::WriteBytes("$drive\compressed\ntfs.bin", 400000)
		& compact /c "$drive\compressed\ntfs.bin" | Out-Null
		[FixtureScenarios]::WriteBytes("$drive\compressed\wof.bin", 400000)
		& compact /c /exe:lzx "$drive\compressed\wof.bin" | Out-Null

		New-Item -ItemType Directory -Force -Path "$drive\targets\real" | Out-Null
		[FixtureScenarios]::WriteBytes("$drive\targets\real\data.bin", 9000)
		& cmd /c mklink /J "$drive\junction" "$drive\targets\real" | Out-Null
		& cmd /c mklink /D "$drive\symlink" "$drive\targets\real" | Out-Null
		New-Item -ItemType Directory -Force -Path "$drive\mountpoint" | Out-Null
		$systemVolume = (Get-CimInstance Win32_Volume -Filter "DriveLetter='$($env:SystemDrive)'").DeviceID
		& mountvol "$drive\mountpoint" $systemVolume | Out-Null

		[FixtureScenarios]::WriteBytes("$drive\attrlist\shared.bin", 4096)
		for ($i = 0; $i -lt 200; $i++) {
			& cmd /c mklink /H "$drive\attrlist\name-with-a-long-suffix-to-fill-the-record-$i.bin" "$drive\attrlist\shared.bin" | Out-Null
		}

		$odd = "$drive\odd-" + [string][char]0xD800 + ".txt"
		[System.IO.File]::WriteAllBytes($odd, [byte[]]::new(1234))

		[FixtureScenarios]::WriteBytes("$drive\deleted\gone.bin", 50000)
		Remove-Item "$drive\deleted\gone.bin" -Force
	}

	static [void] Cleanup([string]$drive) {
		& mountvol "$drive\mountpoint" /D 2>&1 | Out-Null
	}
}

#endregion Classes
