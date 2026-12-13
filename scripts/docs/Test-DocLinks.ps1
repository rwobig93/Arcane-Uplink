<#
.SYNOPSIS
	Fails when a relative link, heading anchor or image in tracked Markdown
	does not resolve, and warns about unreferenced images.

.DESCRIPTION
	Enumerates the tracked `*.md` files (`git ls-files`), parses inline links,
	images, reference definitions and HTML `src`/`href` attributes (code
	fences and code spans are skipped), skips `http(s):`, `mailto:` and other
	scheme targets, resolves every other target relative to the file that
	holds it and checks that it exists. For `#anchor` targets into a Markdown
	file it compares against that file's GitHub/GitLab heading slugs
	(lowercase, punctuation stripped, spaces to `-`, repeated headings get
	`-1`, `-2`, ... suffixes) and explicit `<a id>`/`<a name>` anchors.

	Images in the image directory that no Markdown file references are
	reported as warnings and do not change the exit code.

	Prints one `file:line target (reason)` line per failure and exits 1 when
	any exist.

.PARAMETER Root
	Repository root. Default: two levels above this script.

.PARAMETER ImageDirectory
	Image folder (relative to Root) checked for unreferenced files. Default
	docs/user/images.

.PARAMETER NoGit
	Scan every `*.md` under Root instead of `git ls-files`, for fixtures that
	are not a git repository.

.EXAMPLE
	powershell -ExecutionPolicy Bypass -File scripts/docs/Test-DocLinks.ps1

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/docs/Test-DocLinks.ps1
#>
[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Root,

	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$ImageDirectory = "docs/user/images",

	[Parameter(Mandatory = $false)]
	[switch]$NoGit
)

#region Classes
class DocLinkChecker {
	[string]$Root
	[string]$ImageDirectory
	[bool]$NoGit
	[hashtable]$AnchorCache = @{}
	[System.Collections.Generic.HashSet[string]]$Referenced = (New-Object "System.Collections.Generic.HashSet[string]" ([System.StringComparer]::OrdinalIgnoreCase))

	DocLinkChecker([string]$root, [string]$imageDirectory, [bool]$noGit) {
		$this.Root = [System.IO.Path]::GetFullPath($root)
		$this.ImageDirectory = $imageDirectory
		$this.NoGit = $noGit
	}

	# GitHub/GitLab heading slug for one heading text (without the duplicate suffix).
	static [string] Slug([string]$heading) {
		$text = $heading.Trim()
		$text = [regex]::Replace($text, "!?\[([^\]]*)\]\([^)]*\)", "`$1")
		$text = $text.Replace("``", "").Replace("*", "")
		$text = $text.ToLowerInvariant()
		$text = [regex]::Replace($text, "[^\p{L}\p{N}\p{M} _-]", "")
		return $text.Replace(" ", "-")
	}

	# Every anchor a Markdown text defines: heading slugs with duplicate
	# suffixes plus explicit id/name attributes.
	static [string[]] Anchors([string]$text) {
		$anchors = New-Object "System.Collections.Generic.List[string]"
		$seen = @{}
		$inFence = $false
		foreach ($line in ($text -split "\r?\n")) {
			if ($line -match '^\s*(```|~~~)') {
				$inFence = -not $inFence
				continue
			}
			if ($inFence) {
				continue
			}
			$heading = [regex]::Match($line, "^ {0,3}#{1,6}\s+(.*?)(\s+#+)?\s*$")
			if ($heading.Success) {
				$slug = [DocLinkChecker]::Slug($heading.Groups[1].Value)
				if ($seen.ContainsKey($slug)) {
					$seen[$slug] = $seen[$slug] + 1
					[void]$anchors.Add("$slug-$($seen[$slug])")
				}
				else {
					$seen[$slug] = 0
					[void]$anchors.Add($slug)
				}
			}
			foreach ($m in [regex]::Matches($line, "<a\s[^>]*?(?:id|name)\s*=\s*[""']([^""']+)[""']")) {
				[void]$anchors.Add($m.Groups[1].Value.ToLowerInvariant())
			}
		}
		return $anchors.ToArray()
	}

	# Link targets of one line as plain strings: inline links and images,
	# reference definitions and HTML src/href attributes.
	static [string[]] Targets([string]$line) {
		$targets = New-Object "System.Collections.Generic.List[string]"
		$clean = [regex]::Replace($line, "``[^``]*``", "")
		foreach ($m in [regex]::Matches($clean, "!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+(?:""[^""]*""|'[^']*'))?\s*\)")) {
			[void]$targets.Add($m.Groups[1].Value)
		}
		$definition = [regex]::Match($clean, "^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s+.*)?$")
		if ($definition.Success) {
			[void]$targets.Add($definition.Groups[1].Value)
		}
		foreach ($m in [regex]::Matches($clean, "(?:src|href)\s*=\s*[""']([^""']+)[""']")) {
			[void]$targets.Add($m.Groups[1].Value)
		}
		return $targets.ToArray()
	}

	[string[]] MarkdownFiles() {
		$paths = @()
		if (-not $this.NoGit) {
			$listed = & git -C $this.Root ls-files -- "*.md"
			if ($LASTEXITCODE -ne 0) {
				throw "git ls-files failed in $($this.Root)"
			}
			$paths = @($listed | Where-Object { $_ })
		}
		else {
			$prefix = $this.Root.TrimEnd("\", "/").Length + 1
			$paths = @(Get-ChildItem -Path $this.Root -Recurse -Filter "*.md" -File | ForEach-Object { $_.FullName.Substring($prefix) })
		}
		return @($paths | Where-Object { Test-Path -LiteralPath (Join-Path $this.Root $_) -PathType Leaf })
	}

	[string[]] AnchorsOf([string]$fullPath) {
		if (-not $this.AnchorCache.ContainsKey($fullPath)) {
			$text = [System.IO.File]::ReadAllText($fullPath)
			$this.AnchorCache[$fullPath] = [DocLinkChecker]::Anchors($text)
		}
		return $this.AnchorCache[$fullPath]
	}

	# One failure message per broken target, formatted `file:line target (reason)`.
	[string[]] Check() {
		$failures = New-Object "System.Collections.Generic.List[string]"
		foreach ($relative in $this.MarkdownFiles()) {
			$fullPath = Join-Path $this.Root $relative
			$inFence = $false
			$lineNumber = 0
			foreach ($line in [System.IO.File]::ReadAllLines($fullPath)) {
				$lineNumber++
				if ($line -match '^\s*(```|~~~)') {
					$inFence = -not $inFence
					continue
				}
				if ($inFence) {
					continue
				}
				foreach ($target in [DocLinkChecker]::Targets($line)) {
					$reason = $this.Resolve($fullPath, $target)
					if ($reason) {
						[void]$failures.Add(("{0}:{1} {2} ({3})" -f $relative.Replace("\", "/"), $lineNumber, $target, $reason))
					}
				}
			}
		}
		return $failures.ToArray()
	}

	# Returns a failure reason, or $null when the target resolves.
	[string] Resolve([string]$fromFile, [string]$target) {
		if ($target -match "^[A-Za-z][A-Za-z0-9+.-]*:" -or $target.StartsWith("//")) {
			return $null
		}
		$pathPart = $target
		$anchor = $null
		$hash = $target.IndexOf("#")
		if ($hash -ge 0) {
			$pathPart = $target.Substring(0, $hash)
			$anchor = [uri]::UnescapeDataString($target.Substring($hash + 1))
		}
		$query = $pathPart.IndexOf("?")
		if ($query -ge 0) {
			$pathPart = $pathPart.Substring(0, $query)
		}
		$pathPart = [uri]::UnescapeDataString($pathPart)

		if ($pathPart -eq "") {
			$resolved = $fromFile
		}
		elseif ($pathPart.StartsWith("/")) {
			$resolved = Join-Path $this.Root $pathPart.TrimStart("/")
		}
		else {
			$resolved = Join-Path (Split-Path -Parent $fromFile) $pathPart
		}
		try {
			$resolved = [System.IO.Path]::GetFullPath($resolved)
		}
		catch {
			return "invalid path"
		}
		if (-not (Test-Path -LiteralPath $resolved)) {
			return "missing file"
		}
		[void]$this.Referenced.Add($resolved)
		if ($anchor -and $resolved -like "*.md" -and (Test-Path -LiteralPath $resolved -PathType Leaf)) {
			if ($this.AnchorsOf($resolved) -notcontains $anchor.ToLowerInvariant()) {
				return "missing anchor"
			}
		}
		return $null
	}

	# Images in the image directory that no checked Markdown file references.
	# Call after Check().
	[string[]] Orphans() {
		$directory = Join-Path $this.Root $this.ImageDirectory
		if (-not (Test-Path -LiteralPath $directory -PathType Container)) {
			return @()
		}
		$orphans = New-Object "System.Collections.Generic.List[string]"
		foreach ($file in Get-ChildItem -LiteralPath $directory -File -Recurse) {
			if (-not $this.Referenced.Contains($file.FullName)) {
				[void]$orphans.Add($file.FullName.Substring($this.Root.TrimEnd("\", "/").Length + 1).Replace("\", "/"))
			}
		}
		return $orphans.ToArray()
	}
}
#endregion

#region Script Execution
try {
	if (-not $Root) {
		$Root = Join-Path (Split-Path -Parent $PSCommandPath) "..\.."
	}
	$checker = [DocLinkChecker]::new($Root, $ImageDirectory, [bool]$NoGit)
	$failures = $checker.Check()
	foreach ($orphan in $checker.Orphans()) {
		Write-Host "warning: unreferenced image $orphan" -ForegroundColor Yellow
	}
	foreach ($failure in $failures) {
		Write-Host $failure -ForegroundColor Red
	}
	if ($failures.Count -gt 0) {
		Write-Host "Test-DocLinks: $($failures.Count) broken link(s)" -ForegroundColor Red
		$global:LASTEXITCODE = 1
	}
	else {
		Write-Host "Test-DocLinks: all relative links, anchors and images resolve" -ForegroundColor Green
		$global:LASTEXITCODE = 0
	}
}
catch {
	Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
	$global:LASTEXITCODE = 1
}
exit $LASTEXITCODE
#endregion
