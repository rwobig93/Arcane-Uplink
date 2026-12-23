#!/usr/bin/env bash
# CI release:manifest: writes <dist>/latest.json via
# `cargo xtask updater-manifest` from the merged build:windows +
# build:linux dist artifacts. Installer URLs point at the release's
# /-/releases/v<V>/downloads/<file> paths (direct_asset_path links).
# A second manifest, <dist>/github/latest.json, points at the GitHub release
# (releases/download/v<V>/<file>) with the GitHub release page in its notes.
# Its `notes` come from git-cliff (`cargo xtask version notes --summary`), so
# the job needs full history with tags (GIT_DEPTH: "0"; fetched here).
#
# Usage: scripts/ci/release-manifest.sh <dist-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-manifest.sh <dist-dir>}"
GITHUB_RELEASE_URL="${GITHUB_RELEASE_URL:-https://github.com/rwobig93/Arcane-Uplink}"
readonly GITHUB_RELEASE_URL

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env RELEASE_PROJECT_URL
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
ci_require_release_history
[[ "${CI_PROJECT_URL:-}" == "$RELEASE_PROJECT_URL" ]] || ci_die "CI_PROJECT_URL '${CI_PROJECT_URL:-}' differs from the contract URL '$RELEASE_PROJECT_URL' the agent trusts"

while IFS= read -r installer; do
	ci_require_file "$dist/$installer"
	ci_require_file "$dist/$installer.sha256"
	ci_require_file "$dist/$installer.sig"
done < <(ci_release_installers "$version")

base_url="$RELEASE_PROJECT_URL/-/releases/v$version/downloads"
release_url="$RELEASE_PROJECT_URL/-/releases/v$version"

# Short plain text the app's Updates view shows: the release's changes (up to
# five listed, else counts per group) and the release page link, rendered by
# `cargo xtask version notes --summary` with git-cliff.
notes_text="$(cargo xtask version notes --version "$version" --summary "$release_url")" ||
	ci_die "cargo xtask version notes --summary failed for $version"
[[ -n "$notes_text" ]] || ci_die "cargo xtask version notes --summary printed nothing for $version"

cargo xtask updater-manifest \
	--version "$version" \
	--dir "$dist" \
	--base-url "$base_url" \
	--out "$dist/latest.json" \
	--notes "$notes_text" || ci_die "cargo xtask updater-manifest failed"

ci_require_file "$dist/latest.json"
grep -q "\"version\": *\"$version\"" "$dist/latest.json" || ci_die "$dist/latest.json does not declare version $version"
cat "$dist/latest.json" >&2

# Second manifest for the GitHub release: same installers, GitHub download and
# release page URLs. The GitLab manifest above stays as is (old clients poll it
# and new clients fall back to it).
github_base_url="$GITHUB_RELEASE_URL/releases/download/v$version"
github_release_url="$GITHUB_RELEASE_URL/releases/tag/v$version"
github_manifest="$dist/github/latest.json"

github_notes_text="$(cargo xtask version notes --version "$version" --summary "$github_release_url")" ||
	ci_die "cargo xtask version notes --summary failed for $version (GitHub)"
[[ -n "$github_notes_text" ]] || ci_die "cargo xtask version notes --summary printed nothing for $version (GitHub)"

mkdir -p "$dist/github"
cargo xtask updater-manifest \
	--version "$version" \
	--dir "$dist" \
	--base-url "$github_base_url" \
	--out "$github_manifest" \
	--notes "$github_notes_text" || ci_die "cargo xtask updater-manifest (GitHub) failed"

ci_require_file "$github_manifest"
grep -q "\"version\": *\"$version\"" "$github_manifest" || ci_die "$github_manifest does not declare version $version"
bad_urls="$(grep -o '"url": *"[^"]*"' "$github_manifest" | grep -vF "\"$github_base_url/" || true)"
[[ -z "$bad_urls" ]] || ci_die "$github_manifest has URLs outside $github_base_url/: $bad_urls"
grep -q '"url"' "$github_manifest" || ci_die "$github_manifest lists no platform URLs"
cat "$github_manifest" >&2
