#!/usr/bin/env bash
# CI release:publish: uploads every release file (the installer
# list) to the generic package registry as
# <RELEASE_PACKAGE_NAME>/<V>/<file> with CI_JOB_TOKEN, then writes the inputs
# release:create needs:
#   <out>/assets-links.json  glab --assets-links (direct_asset_path /<file>)
#   <out>/notes.md           release notes
# The PawnIO source archives are generated into <dist-dir> first and published
# like the other files (link_type other). Fails before uploading anything if any
# expected file is missing.
#
# Retry safety: every file is compared with the registry before the first
# upload. One already there with the same bytes is skipped, one with different
# bytes stops the job, and only missing ones are uploaded, so a run that stopped
# half way can be repeated although the registry refuses duplicates. A tag
# v<V> is accepted only at $CI_COMMIT_SHA: anywhere else it is another release.
#
# The release guard (check-release-binaries.sh) scans dist before any upload,
# and each SBOM archive must match its .sha256 (its .sig is required with the rest).
#
# Usage: scripts/ci/release-publish.sh <dist-dir> <out-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-publish.sh <dist-dir> <out-dir>}"
out="${2:?usage: release-publish.sh <dist-dir> <out-dir>}"

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env RELEASE_PACKAGE_NAME
ci_require_env RELEASE_PROJECT_URL
ci_require_env CI_JOB_TOKEN
ci_require_env CI_API_V4_URL
ci_require_env CI_PROJECT_ID
ci_require_env CI_COMMIT_SHA
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"

bash scripts/ci/release-pawnio-sources.sh "$dist" || ci_die "generating the PawnIO source archives failed"
mapfile -t files < <(ci_release_files "$version"; ci_release_sources)
for file in "${files[@]}"; do
	[[ "$file" =~ ^[A-Za-z0-9._-]+$ ]] || ci_die "asset name '$file' has characters unsafe for package/link URLs"
	ci_require_file "$dist/$file"
done

bash scripts/ci/check-release-binaries.sh "$dist" || ci_die "release guard failed - not publishing"

# The SBOM archives are checksummed before release:sign adds their .sig.
while IFS= read -r sbom; do
	(cd "$dist" && sha256sum --check --strict --quiet "$sbom.sha256") || ci_die "$dist/$sbom does not match $sbom.sha256 - not publishing"
done < <(ci_release_sboms "$version")

# An annotated tag lists its commit on a second, peeled `^{}` line.
tag_commit="$(git ls-remote --tags origin "refs/tags/v$version" "refs/tags/v$version^{}" | tail -n 1 | cut -f1)" ||
	ci_die "git ls-remote for tag v$version failed - not publishing"
[[ -z "$tag_commit" || "$tag_commit" == "$CI_COMMIT_SHA" ]] ||
	ci_die "tag v$version already exists at $tag_commit, this pipeline releases $CI_COMMIT_SHA - not publishing"

package_url="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic/$RELEASE_PACKAGE_NAME/$version"
mkdir -p "$out"

work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT

# Succeeds when the registry holds $1 with the bytes of dist, fails when it
# does not hold it, and ends the job on different bytes or any other answer.
registry_has() {
	local file="$1" status
	status="$(curl --silent --show-error --connect-timeout 20 --retry 3 --retry-delay 5 \
		--header "JOB-TOKEN: $CI_JOB_TOKEN" --output "$work/remote" --write-out '%{http_code}' "$package_url/$file")" ||
		ci_die "$file could not be fetched from $package_url - not publishing"
	case "$status" in
		404) return 1 ;;
		200) ;;
		*) ci_die "fetching $file from $package_url returned HTTP $status - not publishing" ;;
	esac
	cmp --silent -- "$work/remote" "$dist/$file" ||
		ci_die "$file differs from the package already uploaded for $version - not publishing"
}

missing=()
for file in "${files[@]}"; do
	registry_has "$file" || missing+=("$file")
done
ci_log "$((${#files[@]} - ${#missing[@]})) of ${#files[@]} files are already in the registry and match dist"

# Notes before any upload: they read the rpm key fingerprint, so a missing or
# malformed one stops the release with nothing uploaded.
bash scripts/ci/release-notes.sh "$out/notes.md" "$dist" || ci_die "composing the release notes failed"

for file in ${missing[@]+"${missing[@]}"}; do
	ci_log "uploading $file"
	curl --fail-with-body --silent --show-error \
		--header "JOB-TOKEN: $CI_JOB_TOKEN" \
		--upload-file "$dist/$file" \
		"$package_url/$file" >/dev/null || ci_die "upload of $file to $package_url failed"
done

links="$out/assets-links.json"
printf '[' >"$links"
separator=""
for file in "${files[@]}"; do
	case "$file" in
		*-source.tar.gz | *.sbom.tar.gz | *.sha256 | *.sig | *.asc | *.txt | latest.json) link_type="other" ;;
		*) link_type="package" ;;
	esac
	printf '%s{"name":"%s","url":"%s/%s","direct_asset_path":"/%s","link_type":"%s"}' \
		"$separator" "$file" "$package_url" "$file" "$file" "$link_type" >>"$links"
	separator=","
done
printf ']\n' >>"$links"

ci_log "published ${#files[@]} files to $package_url"
