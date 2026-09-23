#!/usr/bin/env bash
# CI release:publish (item 11-7): uploads every release file (contract list,
# temp/todo/11-9) to the generic package registry as
# <RELEASE_PACKAGE_NAME>/<V>/<file> with CI_JOB_TOKEN, then writes the inputs
# release:create needs:
#   <out>/assets-links.json  glab --assets-links (direct_asset_path /<file>)
#   <out>/notes.md           release notes
# Fails before uploading anything if any expected file is missing.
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
ci_require_env CI_JOB_TOKEN
ci_require_env CI_API_V4_URL
ci_require_env CI_PROJECT_ID
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"

mapfile -t files < <(ci_release_files "$version")
for file in "${files[@]}"; do
	[[ "$file" =~ ^[A-Za-z0-9._-]+$ ]] || ci_die "asset name '$file' has characters unsafe for package/link URLs"
	ci_require_file "$dist/$file"
done

set +e
git ls-remote --exit-code --tags origin "refs/tags/v$version" >/dev/null
remote_status=$?
set -e
[[ "$remote_status" -eq 2 ]] || ci_die "tag v$version already exists on origin (or ls-remote failed, exit $remote_status) - not publishing"

package_url="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic/$RELEASE_PACKAGE_NAME/$version"
mkdir -p "$out"
links="$out/assets-links.json"
printf '[' >"$links"
separator=""
for file in "${files[@]}"; do
	ci_log "uploading $file"
	curl --fail-with-body --silent --show-error \
		--header "JOB-TOKEN: $CI_JOB_TOKEN" \
		--upload-file "$dist/$file" \
		"$package_url/$file" >/dev/null || ci_die "upload of $file to $package_url failed"
	case "$file" in
		*.sha256 | *.sig | latest.json) link_type="other" ;;
		*) link_type="package" ;;
	esac
	printf '%s{"name":"%s","url":"%s/%s","direct_asset_path":"/%s","link_type":"%s"}' \
		"$separator" "$file" "$package_url" "$file" "$file" "$link_type" >>"$links"
	separator=","
done
printf ']\n' >>"$links"

{
	printf '## Arcane Uplink v%s\n\n' "$version"
	printf 'Commit: %s\n\n' "$CI_COMMIT_SHA"
	printf 'Installers are signed for the in-app updater (minisign, see packaging/updater/). '
	printf 'They are not Authenticode-signed. Verify downloads with the matching .sha256 files.\n'
} >"$out/notes.md"

ci_log "published ${#files[@]} files to $package_url"
