<#
.SYNOPSIS
	Pester spec for [DocLinkChecker] (scripts/docs/Test-DocLinks.ps1): heading
	slugs, link extraction and a fixture tree with a good link, a missing file,
	a missing anchor, a missing image and an orphan image. No git needed.
#>

$scriptPath = Join-Path (Split-Path -Parent $PSScriptRoot) "Test-DocLinks.ps1"
$content = Get-Content -Path $scriptPath -Raw
$match = [regex]::Match($content, "(?s)class DocLinkChecker \{.*?\r?\n\}\r?\n#endregion")
if (-not $match.Success) {
	throw "no 'class DocLinkChecker' block found in $scriptPath"
}
Invoke-Expression $match.Value.Replace("#endregion", "")

function New-FixtureTree {
	$root = Join-Path ([System.IO.Path]::GetTempPath()) ("doclinks-" + [guid]::NewGuid().ToString("N"))
	New-Item -ItemType Directory -Path (Join-Path $root "docs/images") -Force | Out-Null
	Set-Content -Path (Join-Path $root "docs/images/used.png") -Value "x"
	Set-Content -Path (Join-Path $root "docs/images/orphan.png") -Value "x"
	Set-Content -Path (Join-Path $root "docs/other.md") -Value @("# Other", "", "## Same", "", "## Same")
	return $root
}

Describe "DocLinkChecker.Slug" {
	It "lowercases, strips punctuation and joins words with dashes" {
		[DocLinkChecker]::Slug("Windows protected your PC!") | Should Be "windows-protected-your-pc"
	}

	It "keeps the text of code spans and links" {
		[DocLinkChecker]::Slug("The ``cargo xtask`` [guide](x.md)") | Should Be "the-cargo-xtask-guide"
	}
}

Describe "DocLinkChecker.Anchors" {
	It "suffixes repeated headings and skips code fences" {
		$text = "# One`n## Same`n## Same`n``````text`n# Hidden`n``````"
		([DocLinkChecker]::Anchors($text)) -join "," | Should Be "one,same,same-1"
	}
}

Describe "DocLinkChecker.Targets" {
	It "finds inline links, images and html attributes but not code spans" {
		$targets = [DocLinkChecker]::Targets("[a](a.md) ![b](b.png ""t"") <img src=""c.png""> ``[no](no.md)``")
		$targets -join "," | Should Be "a.md,b.png,c.png"
	}
}

Describe "DocLinkChecker.Check" {
	It "accepts good links and anchors" {
		$root = New-FixtureTree
		Set-Content -Path (Join-Path $root "docs/index.md") -Value @("[ok](other.md#same-1) ![i](images/used.png) [web](https://example.com) [self](#top)", "", "# Top")
		$failures = [DocLinkChecker]::new($root, "docs/images", $true).Check()
		@($failures).Count | Should Be 0
		Remove-Item -Recurse -Force $root
	}

	It "reports a missing file, a missing anchor and a missing image" {
		$root = New-FixtureTree
		Set-Content -Path (Join-Path $root "docs/index.md") -Value @("[gone](nope.md)", "[anchor](other.md#nothing)", "![img](images/missing.png)")
		$failures = [DocLinkChecker]::new($root, "docs/images", $true).Check()
		@($failures).Count | Should Be 3
		$failures[0] | Should Be "docs/index.md:1 nope.md (missing file)"
		$failures[1] | Should Be "docs/index.md:2 other.md#nothing (missing anchor)"
		$failures[2] | Should Be "docs/index.md:3 images/missing.png (missing file)"
		Remove-Item -Recurse -Force $root
	}

	It "lists an image no Markdown references as an orphan" {
		$root = New-FixtureTree
		Set-Content -Path (Join-Path $root "docs/index.md") -Value @("![i](images/used.png)")
		$checker = [DocLinkChecker]::new($root, "docs/images", $true)
		[void]$checker.Check()
		$checker.Orphans() -join "," | Should Be "docs/images/orphan.png"
		Remove-Item -Recurse -Force $root
	}
}
