<#
.SYNOPSIS
	Creates the fictional folder tree the Storage documentation screenshots scan,
	and optionally a helper process that holds one of its files open.

.DESCRIPTION
	Writes a tree with fictional names and a realistic size spread (a few large
	media files, archives and installers, many small documents and caches) under
	target/demo-storage/tree. Large files are sparse where the file system
	supports it, so the tree costs little disk space but reports its full logical
	size. Sparse files allocate almost nothing, so capture the Storage tab with the
	logical size mode (ui_state "resources.storage.size_mode": "logical").

	Point a debug uplink-ui at the tree with ARCANE_UPLINK_STORAGE_ROOT=<Root> and
	start the scan on open with ui_state "resources.storage.autoscan": true. The
	scan lists real paths, so reach the tree through a neutral path (for example
	`subst X: <Root>` and ARCANE_UPLINK_STORAGE_ROOT=X:\) when the shot must not
	show where the repository lives.

	-Hold starts a harmless PowerShell process that keeps one tree file open
	without delete sharing, so deleting that file in Storage lists the process as
	a holder. The holder's process id is written to the pipeline; pass it to
	-StopHolder to end it.

.PARAMETER Root
	Folder the tree is created in. Default target/demo-storage/tree under the
	repository.

.PARAMETER Hold
	Starts the holder process on the tree file HeldFile and writes its id.

.PARAMETER HeldFile
	Tree-relative path of the file the holder keeps open.

.PARAMETER StopHolder
	Stops the holder process with this id and exits without creating the tree.

.EXAMPLE
	.\New-StorageDemoTree.ps1

.EXAMPLE
	$holder = .\New-StorageDemoTree.ps1 -Hold
	.\New-StorageDemoTree.ps1 -StopHolder $holder

.NOTES
	Author: Arcane Uplink
	Source: scripts/docs/New-StorageDemoTree.ps1
#>

[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Root,

	[Parameter(Mandatory = $false)]
	[switch]$Hold,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$HeldFile = "Backups/northwind-archive-2023.zip",

	[Parameter(Mandatory = $false)]
	[ValidateRange(1, [int]::MaxValue)]
	[int]$StopHolder
)

#region Script Execution
try {
	if ($PSBoundParameters.ContainsKey("StopHolder")) {
		[StorageDemoHolder]::Stop($StopHolder)
		Exit 0
	}
	if (-not $Root) {
		$Root = Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) "target/demo-storage/tree"
	}
	$tree = [StorageDemoTree]::new($Root)
	$tree.Create()
	[Logger]::Log("Demo tree ready: $($tree.Root) ($($tree.Count) files)", "Green")
	if ($Hold) {
		Write-Output ([StorageDemoHolder]::Start((Join-Path $tree.Root $HeldFile)))
	}
	Exit 0
} catch {
	[Logger]::Log("FAILURE: $($PSItem.ToString())", "Red")
	Exit 1
}
#endregion

#region Classes
class Logger {
	static [void] Log([string]$message, [string]$color) {
		[Console]::Error.WriteLine($message)
	}
}

class StorageDemoTree {
	[string]$Root
	[int]$Count = 0

	# Tree-relative path, size in MiB. Sizes are logical; files above SparseFloorMiB are sparse.
	static [object[]] $Files = @(
		@("Media/Footage/harbor-timelapse.mov", 1850),
		@("Media/Footage/market-day.mp4", 920),
		@("Media/Footage/lighthouse-drone.mp4", 610),
		@("Media/Music/field-recordings.flac", 340),
		@("Media/Music/rooftop-session.wav", 280),
		@("Media/Photos/2024/coast-panorama.tiff", 190),
		@("Media/Photos/2024/street-series-01.raw", 48),
		@("Media/Photos/2024/street-series-02.raw", 46),
		@("Media/Photos/2024/street-series-03.raw", 47),
		@("Media/Photos/2023/harvest-festival.raw", 52),
		@("Media/Photos/2023/ferry-crossing.jpg", 9),
		@("Backups/northwind-archive-2023.zip", 1240),
		@("Backups/laptop-image-spring.7z", 760),
		@("Backups/documents-2022.zip", 210),
		@("Downloads/ubuntu-installer.iso", 650),
		@("Downloads/design-suite-setup.exe", 420),
		@("Downloads/conference-recordings.zip", 380),
		@("Downloads/font-collection.zip", 64),
		@("Projects/lighthouse/build/lighthouse.pack", 520),
		@("Projects/lighthouse/build/lighthouse-debug.pdb", 190),
		@("Projects/lighthouse/assets/textures.bundle", 310),
		@("Projects/lighthouse/src/main.rs", 1),
		@("Projects/lighthouse/src/render.rs", 1),
		@("Projects/harborline/dataset.parquet", 450),
		@("Projects/harborline/model.bin", 170),
		@("Documents/Reports/annual-review.pdf", 18),
		@("Documents/Reports/budget-forecast.xlsx", 6),
		@("Documents/Reports/site-survey.docx", 4),
		@("Caches/thumbnails.db", 240),
		@("Caches/render-cache.bin", 160),
		@("Caches/browser-cache.bin", 95)
	)

	static [int] $SparseFloorMiB = 8

	StorageDemoTree([string]$root) {
		$this.Root = $root
	}

	[void] Create() {
		if (Test-Path -LiteralPath $this.Root) {
			Remove-Item -LiteralPath $this.Root -Recurse -Force
		}
		New-Item -ItemType Directory -Path $this.Root -Force | Out-Null
		$this.Root = (Resolve-Path -LiteralPath $this.Root).Path
		foreach ($entry in [StorageDemoTree]::Files) {
			$this.WriteFile($entry[0], [int64]$entry[1] * 1MB)
		}
		$this.WriteNotes()
	}

	# Many small files so the tree has realistic file counts per folder.
	[void] WriteNotes() {
		foreach ($index in 1..40) {
			$name = "Documents/Notes/meeting-{0:D2}.txt" -f $index
			$this.WriteFile($name, 2KB + ($index * 337))
		}
		foreach ($index in 1..25) {
			$name = "Caches/previews/preview-{0:D3}.png" -f $index
			$this.WriteFile($name, 30KB + ($index * 4099))
		}
	}

	[void] WriteFile([string]$relative, [int64]$length) {
		$path = Join-Path $this.Root $relative
		New-Item -ItemType Directory -Path (Split-Path $path -Parent) -Force | Out-Null
		$stream = [System.IO.File]::Create($path)
		try {
			if ($length -ge ([StorageDemoTree]::SparseFloorMiB * 1MB)) {
				$stream.Close()
				$this.MarkSparse($path)
				$stream = [System.IO.File]::OpenWrite($path)
				$stream.SetLength($length)
			} else {
				$bytes = [byte[]]::new($length)
				[System.Random]::new($relative.GetHashCode() -band 0x7fffffff).NextBytes($bytes)
				$stream.Write($bytes, 0, $bytes.Length)
			}
		} finally {
			$stream.Dispose()
		}
		$this.Count++
	}

	[void] MarkSparse([string]$path) {
		if ($env:OS -ne "Windows_NT") {
			return
		}
		& fsutil.exe sparse setflag $path 2>&1 | Out-Null
	}
}

class StorageDemoHolder {
	# Keeps the file open without delete sharing, so removing it fails with a sharing violation.
	static [int] Start([string]$path) {
		$escaped = $path.Replace("'", "''")
		$command = "`$s = [System.IO.File]::Open('$escaped', 'Open', 'Read', 'Read'); Start-Sleep -Seconds 3600"
		$process = Start-Process -FilePath (Get-Process -Id $global:PID).Path -ArgumentList @("-NoProfile", "-WindowStyle", "Hidden", "-Command", $command) -PassThru
		Start-Sleep -Milliseconds 1500
		return $process.Id
	}

	static [void] Stop([int]$id) {
		Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
	}
}
#endregion
