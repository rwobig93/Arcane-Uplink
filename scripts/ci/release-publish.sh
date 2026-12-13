#!/usr/bin/env bash
# CI release:publish: uploads every release file (the installer
# list) to the generic package registry as
# <RELEASE_PACKAGE_NAME>/<V>/<file> with CI_JOB_TOKEN, then writes the inputs
# release:create needs:
#   <out>/assets-links.json  glab --assets-links (direct_asset_path /<file>)
#   <out>/notes.md           release notes
# The PawnIO source archives are generated into <dist-dir> first and published
# like the other files (link_type other). Fails before uploading anything if any expected file is missing. When the tag
# already exists (a retry), uploads are skipped if the registry packages match
# dist byte for byte, and the job fails otherwise.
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

set +e
git ls-remote --exit-code --tags origin "refs/tags/v$version" >/dev/null
remote_status=$?
set -e
tag_exists=0
case "$remote_status" in
	0) tag_exists=1 ;;
	2) ;;
	*) ci_die "git ls-remote for tag v$version failed (exit $remote_status) - not publishing" ;;
esac

package_url="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic/$RELEASE_PACKAGE_NAME/$version"
mkdir -p "$out"

# A tag from an earlier run of this release is only acceptable when every
# package already uploaded is byte-identical to dist; anything else is a
# different build under the same version.
if [[ "$tag_exists" -eq 1 ]]; then
	for file in "${files[@]}"; do
		remote_sum="$(curl --fail --silent --show-error \
			--header "JOB-TOKEN: $CI_JOB_TOKEN" "$package_url/$file" | sha256sum | cut -d' ' -f1)" ||
			ci_die "tag v$version already exists and $file could not be fetched from $package_url - not publishing"
		local_sum="$(sha256sum "$dist/$file" | cut -d' ' -f1)"
		[[ "$remote_sum" == "$local_sum" ]] ||
			ci_die "tag v$version already exists and $file differs from the uploaded package - not publishing"
	done
	ci_log "tag v$version already exists and all ${#files[@]} uploaded files match dist - skipping uploads"
fi
# Notes before any upload: they read the rpm key fingerprint, so a missing or
# malformed one stops the release with nothing uploaded.
bash scripts/ci/release-notes.sh "$out/notes.md" "$dist" || ci_die "composing the release notes failed"

links="$out/assets-links.json"
printf '[' >"$links"
separator=""
for file in "${files[@]}"; do
	if [[ "$tag_exists" -eq 0 ]]; then
		ci_log "uploading $file"
		curl --fail-with-body --silent --show-error \
			--header "JOB-TOKEN: $CI_JOB_TOKEN" \
			--upload-file "$dist/$file" \
			"$package_url/$file" >/dev/null || ci_die "upload of $file to $package_url failed"
	fi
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
