<#
.SYNOPSIS
	Pester spec for [UiBuildImage] (scripts/publish-ui-build-image.ps1): tag
	computation, dirty-tree detection, digest parsing and the templates.yml
	variable rewrite. Pure logic - no git, docker or registry.
#>

$scriptPath = Join-Path (Split-Path -Parent $PSScriptRoot) "publish-ui-build-image.ps1"
$content = Get-Content -Path $scriptPath -Raw
$match = [regex]::Match($content, "(?s)#region Classes\r?\n(.*?)#endregion Classes")
if (-not $match.Success) {
	throw "no '#region Classes' block found in $scriptPath"
}
Invoke-Expression $match.Groups[1].Value

$digestA = "sha256:" + ("a" * 64)
$digestB = "sha256:" + ("b" * 64)
$template = "variables:`n  UI_BUILD_TAG: `"1.97.0-000000000000`"`n  UI_BUILD_IMAGE: `"x`"`n"

Describe "UiBuildImage.Tag" {
	It "joins the channel and the first 12 characters of the tree hash" {
		[UiBuildImage]::Tag("1.97.1", "5cf1fc0afa2f0123456789abcdef0123456789ab") | Should Be "1.97.1-5cf1fc0afa2f"
	}

	It "rejects an unpinned channel" {
		{ [UiBuildImage]::Tag("stable", "5cf1fc0afa2f0123") } | Should Throw
	}

	It "rejects a short or non-hex tree hash" {
		{ [UiBuildImage]::Tag("1.97.1", "5cf1fc") } | Should Throw
		{ [UiBuildImage]::Tag("1.97.1", "zzzzzzzzzzzzzzzz") } | Should Throw
	}
}

Describe "UiBuildImage.ReadChannel" {
	It "reads the channel from rust-toolchain.toml" {
		[UiBuildImage]::ReadChannel("[toolchain]`nchannel = `"1.97.1`"`ncomponents = []`n") | Should Be "1.97.1"
	}
}

Describe "UiBuildImage.IsDirty" {
	It "refuses any porcelain output" {
		[UiBuildImage]::IsDirty(@(" M docker/ui-build/Dockerfile")) | Should Be $true
		[UiBuildImage]::IsDirty(@("?? docker/ui-build/new")) | Should Be $true
	}

	It "accepts a clean tree" {
		[UiBuildImage]::IsDirty(@()) | Should Be $false
		[UiBuildImage]::IsDirty(@("")) | Should Be $false
	}
}

Describe "UiBuildImage.ParseDigest" {
	It "returns the digest for the matching repository" {
		$lines = @("other/ui-build@$digestB", "reg/p/ui-build@$digestA")
		[UiBuildImage]::ParseDigest($lines, "reg/p/ui-build") | Should Be $digestA
	}

	It "rejects a malformed digest" {
		{ [UiBuildImage]::ParseDigest(@("reg/p/ui-build@sha256:abc"), "reg/p/ui-build") } | Should Throw
		{ [UiBuildImage]::ParseDigest(@("reg/p/ui-build@sha256:" + ("A" * 64)), "reg/p/ui-build") } | Should Throw
	}

	It "fails when no digest matches the repository" {
		{ [UiBuildImage]::ParseDigest(@("other/ui-build@$digestA"), "reg/p/ui-build") } | Should Throw
	}
}

Describe "UiBuildImage.TagExists" {
	It "treats exit code 0 as an existing tag" {
		[UiBuildImage]::TagExists(0, "{}") | Should Be $true
	}

	It "treats a not-found message as a missing tag" {
		[UiBuildImage]::TagExists(1, "no such manifest: reg/p/ui-build:1.97.1-abc") | Should Be $false
		[UiBuildImage]::TagExists(1, "manifest unknown") | Should Be $false
	}

	It "fails on any other error instead of guessing" {
		{ [UiBuildImage]::TagExists(1, "unauthorized: authentication required") } | Should Throw
	}
}

Describe "UiBuildImage.RewriteVariables" {
	It "inserts UI_BUILD_DIGEST after the tag when absent" {
		$result = [UiBuildImage]::RewriteVariables($template, "1.97.1-5cf1fc0afa2f", $digestA)
		$result | Should Be "variables:`n  UI_BUILD_TAG: `"1.97.1-5cf1fc0afa2f`"`n  UI_BUILD_DIGEST: `"$digestA`"`n  UI_BUILD_IMAGE: `"x`"`n"
	}

	It "is a no-op when run twice with the same values" {
		$once = [UiBuildImage]::RewriteVariables($template, "1.97.1-5cf1fc0afa2f", $digestA)
		$twice = [UiBuildImage]::RewriteVariables($once, "1.97.1-5cf1fc0afa2f", $digestA)
		$twice | Should Be $once
	}

	It "replaces an existing digest" {
		$once = [UiBuildImage]::RewriteVariables($template, "1.97.1-5cf1fc0afa2f", $digestA)
		$next = [UiBuildImage]::RewriteVariables($once, "1.97.2-111111111111", $digestB)
		$next.Contains($digestB) | Should Be $true
		$next.Contains($digestA) | Should Be $false
	}

	It "rewrites only the tag when no digest is given" {
		$result = [UiBuildImage]::RewriteVariables($template, "1.97.1-5cf1fc0afa2f", $null)
		$result.Contains("UI_BUILD_DIGEST") | Should Be $false
	}

	It "rejects a malformed digest" {
		{ [UiBuildImage]::RewriteVariables($template, "1.97.1-5cf1fc0afa2f", "sha256:short") } | Should Throw
	}

	It "fails when the tag variable is missing" {
		{ [UiBuildImage]::RewriteVariables("variables:`n", "1.97.1-5cf1fc0afa2f", $digestA) } | Should Throw
	}
}
