<#
.SYNOPSIS
	Builds docker/ui-build/ and pushes it with the tag the CI variables expect.

.DESCRIPTION
	The CI pipeline never builds the ui-build image. This human-run script builds
	it from docker/ui-build/ and tags it <rust-toolchain channel>-<first 12 chars
	of the git tree hash of docker/ui-build/>. It refuses to run when
	docker/ui-build/ or rust-toolchain.toml has uncommitted changes, so the tag
	always matches the content. Push needs a prior `docker login` with a
	credential that has write_registry.

	With -UpdateVariables, UI_BUILD_TAG and UI_BUILD_DIGEST in
	.gitlab/ci/templates.yml are rewritten (UI_BUILD_DIGEST is inserted after
	UI_BUILD_TAG when absent).

.PARAMETER Image
	Registry repository without a tag. Defaults to $env:CI_REGISTRY_IMAGE/ui-build.

.PARAMETER NoPush
	Build only. No digest is available, so -UpdateVariables then only rewrites the tag.

.PARAMETER Force
	Build and push even when the tag already exists in the registry. Without it
	the script stops, because re-pushing overwrites the tag with a new digest.

.PARAMETER UpdateVariables
	Rewrite UI_BUILD_TAG and UI_BUILD_DIGEST in .gitlab/ci/templates.yml.

.EXAMPLE
	scripts/publish-ui-build-image.ps1 -Image registry.example/group/project/ui-build -UpdateVariables

.NOTES
	Author: Arcane Uplink contributors
	Source: scripts/publish-ui-build-image.ps1
#>

[CmdletBinding()]
param(
	[Parameter(Mandatory = $false)]
	[ValidateNotNullOrEmpty()]
	[string]$Image,

	[Parameter(Mandatory = $false)]
	[switch]$NoPush,

	[Parameter(Mandatory = $false)]
	[switch]$Force,

	[Parameter(Mandatory = $false)]
	[switch]$UpdateVariables
)

$ErrorActionPreference = "Stop"

#region Script Execution
try {
	$repoRoot = Split-Path -Parent $PSScriptRoot
	Set-Location $repoRoot

	if ([string]::IsNullOrEmpty($Image) -and $env:CI_REGISTRY_IMAGE) {
		$Image = "$($env:CI_REGISTRY_IMAGE)/ui-build"
	}
	if ([string]::IsNullOrEmpty($Image)) {
		throw "-Image is required when CI_REGISTRY_IMAGE is not set"
	}

	$dirty = [UiBuildImage]::Git(@("status", "--porcelain", "--", "docker/ui-build", "rust-toolchain.toml"))
	if ([UiBuildImage]::IsDirty($dirty)) {
		throw "docker/ui-build/ or rust-toolchain.toml has uncommitted changes; commit them first so the tag matches the content:`n$($dirty -join "`n")"
	}

	$channel = [UiBuildImage]::ReadChannel((Get-Content -Raw -Path "rust-toolchain.toml"))
	$treeHash = ([UiBuildImage]::Git(@("rev-parse", "HEAD:docker/ui-build")) | Select-Object -First 1)
	$tag = [UiBuildImage]::Tag($channel, $treeHash)
	$reference = "${Image}:$tag"
	Write-Host "Tag: $tag" -ForegroundColor Cyan

	if (-not $NoPush -and -not $Force) {
		$inspect = @(& docker manifest inspect $reference 2>&1)
		if ([UiBuildImage]::TagExists($LASTEXITCODE, ($inspect -join "`n"))) {
			throw "$reference already exists in the registry; pushing again would overwrite it with a new digest. Pass -Force to push anyway"
		}
	}

	[UiBuildImage]::Run("docker", @("build", "--build-arg", "RUST_VERSION=$channel", "-t", $reference, "docker/ui-build"))

	$digest = $null
	if (-not $NoPush) {
		[UiBuildImage]::Run("docker", @("push", $reference))
		$repoDigests = & docker inspect --format "{{range .RepoDigests}}{{println .}}{{end}}" $reference
		if ($LASTEXITCODE -ne 0) {
			throw "docker inspect failed"
		}
		$digest = [UiBuildImage]::ParseDigest(@($repoDigests), $Image)
	}

	Write-Host "UI_BUILD_TAG: `"$tag`"" -ForegroundColor Green
	if ($digest) {
		Write-Host "UI_BUILD_DIGEST: `"$digest`"" -ForegroundColor Green
	}

	if ($UpdateVariables) {
		$templates = Join-Path $repoRoot ".gitlab/ci/templates.yml"
		$original = [System.IO.File]::ReadAllText($templates)
		$updated = [UiBuildImage]::RewriteVariables($original, $tag, $digest)
		if ($updated -ne $original) {
			[System.IO.File]::WriteAllText($templates, $updated, (New-Object System.Text.UTF8Encoding($false)))
			Write-Host "Updated .gitlab/ci/templates.yml" -ForegroundColor Green
		}
		else {
			Write-Host ".gitlab/ci/templates.yml already up to date" -ForegroundColor Cyan
		}
	}
	Exit 0
}
catch {
	Write-Host "FAILURE: $($PSItem.ToString())" -ForegroundColor Red
	Exit 1
}
#endregion Script Execution

#region Classes
class UiBuildImage {
	static [string] ReadChannel([string]$toolchainToml) {
		$match = [regex]::Match($toolchainToml, "(?m)^\s*channel\s*=\s*`"([^`"]+)`"")
		if (-not $match.Success) {
			throw "no channel found in rust-toolchain.toml"
		}
		return $match.Groups[1].Value
	}

	static [string] Tag([string]$channel, [string]$treeHash) {
		if ($channel -notmatch "^\d+\.\d+\.\d+$") {
			throw "channel '$channel' is not a pinned X.Y.Z version"
		}
		if ($treeHash -cnotmatch "^[0-9a-f]{12,64}$") {
			throw "tree hash '$treeHash' is not a git object id"
		}
		return "$channel-$($treeHash.Substring(0, 12))"
	}

	static [bool] IsDirty([string[]]$porcelain) {
		foreach ($line in $porcelain) {
			if (-not [string]::IsNullOrWhiteSpace($line)) {
				return $true
			}
		}
		return $false
	}

	# Picks "<image>@sha256:<64 hex>" out of the RepoDigests lines and returns the digest.
	static [string] ParseDigest([string[]]$repoDigests, [string]$image) {
		foreach ($line in $repoDigests) {
			$text = "$line".Trim()
			if ($text.StartsWith("$image@")) {
				$digest = $text.Substring($image.Length + 1)
				if ($digest -cnotmatch "^sha256:[0-9a-f]{64}$") {
					throw "malformed digest '$digest'"
				}
				return $digest
			}
		}
		throw "no digest for $image in the pushed image's RepoDigests"
	}

	# Rewrites UI_BUILD_TAG and, when given, UI_BUILD_DIGEST; inserts the digest after the tag line when absent.
	static [string] RewriteVariables([string]$yaml, [string]$tag, [string]$digest) {
		$tagPattern = "(?m)^(?<indent>[ \t]*)UI_BUILD_TAG:[ \t]*`"[^`"]*`""
		if (-not [regex]::IsMatch($yaml, $tagPattern)) {
			throw "UI_BUILD_TAG not found in templates.yml"
		}
		$result = [regex]::Replace($yaml, $tagPattern, "`${indent}UI_BUILD_TAG: `"$tag`"")
		if ([string]::IsNullOrEmpty($digest)) {
			return $result
		}
		if ($digest -cnotmatch "^sha256:[0-9a-f]{64}$") {
			throw "malformed digest '$digest'"
		}
		$digestPattern = "(?m)^(?<indent>[ \t]*)UI_BUILD_DIGEST:[ \t]*`"[^`"]*`""
		if ([regex]::IsMatch($result, $digestPattern)) {
			return [regex]::Replace($result, $digestPattern, "`${indent}UI_BUILD_DIGEST: `"$digest`"")
		}
		$insertPattern = "(?m)^(?<line>(?<indent>[ \t]*)UI_BUILD_TAG: `"[^`"]*`")(?<eol>\r?\n)"
		return [regex]::Replace($result, $insertPattern, "`${line}`${eol}`${indent}UI_BUILD_DIGEST: `"$digest`"`${eol}", 1)
	}

	# Reads `docker manifest inspect` output: exit 0 means the tag exists, a not-found message means it does not,
	# anything else (auth, network) is an error rather than a guess.
	static [bool] TagExists([int]$exitCode, [string]$output) {
		if ($exitCode -eq 0) {
			return $true
		}
		if ($output -match "(?i)no such manifest|manifest unknown|not found|name unknown") {
			return $false
		}
		throw "cannot tell whether the tag exists (docker manifest inspect exit $exitCode): $output"
	}

	static [string[]] Git([string[]]$arguments) {
		$output = & git @arguments
		if ($LASTEXITCODE -ne 0) {
			throw "git $($arguments -join ' ') failed"
		}
		return @($output)
	}

	static [void] Run([string]$command, [string[]]$arguments) {
		& $command @arguments
		if ($LASTEXITCODE -ne 0) {
			throw "$command $($arguments[0]) failed with exit code $LASTEXITCODE"
		}
	}
}
#endregion Classes
