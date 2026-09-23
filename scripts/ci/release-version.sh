#!/usr/bin/env bash
# CI release:version (item 11-7): decides the release version for this main
# commit and writes it as a dotenv report for the rest of the release child
# pipeline:
#   RELEASE_VERSION=X.Y.Z  RELEASE_TAG=vX.Y.Z  RELEASE_SKIP=0|1
# Skips (RELEASE_SKIP=1, clean exit) when:
#   - `cargo xtask version next` exits 3 (nothing release-worthy since the
#     latest v* tag),
#   - HEAD is already contained in a v* tag (a newer main pipeline released
#     past this commit first - the `release` resource group is `unordered`,
#     which is safe because of the guards below; switching to oldest_first
#     is optional, documented in packaging/updater/README.md),
#   - the next version is not strictly greater than the highest X.Y.Z v* tag
#     (sort -V; pre-release tags such as v1.2.3-rc.1 are ignored - none exist).
# Fails if tag vX.Y.Z already exists locally or on origin, or if the updater
# signing key is visible to this job (its scope must be release-signing).
#
# Usage: scripts/ci/release-version.sh <dotenv-file>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

out="${1:?usage: release-version.sh <dotenv-file>}"

ci_assert_no_signing_key

[[ "$(git rev-parse --is-shallow-repository)" == "false" ]] || ci_die "shallow clone - set GIT_DEPTH: \"0\" on this job"
git fetch --tags --force --quiet origin || ci_die "git fetch --tags failed"

# Writes the skip dotenv (declared version, no RELEASE_TAG: dotenv values are
# never left empty) and logs why.
write_skip() {
	local current
	current="$(cargo xtask version current)" || ci_die "cargo xtask version current failed"
	ci_is_semver "$current" || ci_die "cargo xtask version current printed '$current', not X.Y.Z"
	printf 'RELEASE_VERSION=%s\nRELEASE_SKIP=1\n' "$current" >"$out"
	ci_log "$1 - later release jobs skip"
	cat "$out" >&2
	exit 0
}

# Highest plain X.Y.Z among the v* tags, or empty when there is none.
highest_release_tag() {
	git tag --list 'v[0-9]*' | sed 's/^v//' | grep -E '^[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -n1 || true
}

# True when X.Y.Z $1 is strictly greater than X.Y.Z $2.
version_gt() {
	[[ "$1" != "$2" && "$(printf '%s\n%s\n' "$1" "$2" | sort -V | tail -n1)" == "$1" ]]
}

containing="$(git tag --list 'v*' --contains HEAD | sort -V | head -n1)"
if [[ -n "$containing" ]]; then
	write_skip "HEAD $(git rev-parse --short HEAD) is already released in $containing (a newer pipeline released first)"
fi

set +e
next="$(cargo xtask version next)"
status=$?
set -e

case "$status" in
	0) ;;
	3) write_skip "nothing release-worthy since the latest v* tag" ;;
	*) ci_die "cargo xtask version next failed (exit $status)" ;;
esac

ci_is_semver "$next" || ci_die "cargo xtask version next printed '$next', not X.Y.Z"
highest="$(highest_release_tag)"
if [[ -n "$highest" ]] && ! version_gt "$next" "$highest"; then
	write_skip "next version $next is not greater than the highest release tag v$highest (out-of-order pipeline)"
fi

tag="v$next"
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null; then
	ci_die "tag $tag already exists locally at $(git rev-list -n1 "$tag") - refusing to re-release"
fi
set +e
git ls-remote --exit-code --tags origin "refs/tags/$tag" >/dev/null
remote_status=$?
set -e
case "$remote_status" in
	2) ;;
	0) ci_die "tag $tag already exists on origin - refusing to re-release" ;;
	*) ci_die "git ls-remote origin failed (exit $remote_status)" ;;
esac
printf 'RELEASE_VERSION=%s\nRELEASE_TAG=%s\nRELEASE_SKIP=0\n' "$next" "$tag" >"$out"
ci_log "releasing $tag at $CI_COMMIT_SHA"
cat "$out" >&2
