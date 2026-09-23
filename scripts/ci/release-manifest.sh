#!/usr/bin/env bash
# CI release:manifest (item 11-7): writes <dist>/latest.json via
# `cargo xtask updater-manifest` (11-6) from the merged build:windows +
# build:linux dist artifacts. Installer URLs point at the release's
# /-/releases/v<V>/downloads/<file> paths (direct_asset_path links).
#
# Usage: scripts/ci/release-manifest.sh <dist-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-manifest.sh <dist-dir>}"

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env RELEASE_PROJECT_URL
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
[[ "${CI_PROJECT_URL:-}" == "$RELEASE_PROJECT_URL" ]] || ci_die "CI_PROJECT_URL '${CI_PROJECT_URL:-}' differs from the contract URL '$RELEASE_PROJECT_URL' the agent trusts"

while IFS= read -r installer; do
	ci_require_file "$dist/$installer"
	ci_require_file "$dist/$installer.sha256"
	ci_require_file "$dist/$installer.sig"
done < <(ci_release_installers "$version")

base_url="$RELEASE_PROJECT_URL/-/releases/v$version/downloads"
cargo xtask updater-manifest \
	--version "$version" \
	--dir "$dist" \
	--base-url "$base_url" \
	--out "$dist/latest.json" \
	--notes "${CI_COMMIT_TITLE:-}" || ci_die "cargo xtask updater-manifest failed"

ci_require_file "$dist/latest.json"
grep -q "\"version\": *\"$version\"" "$dist/latest.json" || ci_die "$dist/latest.json does not declare version $version"
cat "$dist/latest.json" >&2
