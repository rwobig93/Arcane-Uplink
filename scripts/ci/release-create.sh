#!/bin/sh
# CI release:create, POSIX sh - runs in the glab image
# (registry.gitlab.com/gitlab-org/cli, pinned by digest in
# .gitlab/ci/release-pipeline.yml). Creates release v<V> and, through the
# Releases API `ref`, tag v<V> at $CI_COMMIT_SHA, linking every published file
# with direct_asset_path /<file> so
# /-/releases/permalink/latest/downloads/latest.json resolves.
#
# glab release create runs in the script (not the `release:` keyword) so the
# RELEASE_SKIP=1 case can exit 0 cleanly: the keyword's release step always
# runs after a successful script and cannot be skipped from inside the job.
# Auth: GLAB_ENABLE_CI_AUTOLOGIN=true (CI_JOB_TOKEN as JOB-TOKEN); GITLAB_HOST and
# the full --repo URL keep glab off its gitlab.com default host.
#
# Usage: scripts/ci/release-create.sh <release-dir>
set -eu

die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

dir="${1:?usage: release-create.sh <release-dir>}"

if [ "${RELEASE_SKIP:-}" = "1" ]; then
	printf '== RELEASE_SKIP=1 - no release-worthy commits since the latest v* tag; nothing to do\n' >&2
	exit 0
fi

[ -n "${RELEASE_VERSION:-}" ] || die "RELEASE_VERSION missing - release:version dotenv not received"
[ "${GLAB_ENABLE_CI_AUTOLOGIN:-}" = "true" ] || die "GLAB_ENABLE_CI_AUTOLOGIN must be true"
command -v glab >/dev/null 2>&1 || die "glab not found in this image"
for file in "$dir/assets-links.json" "$dir/notes.md"; do
	[ -s "$file" ] || die "expected file missing or empty: $file"
done

tag="v$RELEASE_VERSION"
glab --version >&2

# Retry safety: an existing release is accepted only when its asset links are
# exactly the ones this run would create.
if existing="$(glab release view "$tag" --repo "$CI_PROJECT_URL" --output json \
	--jq '.assets.links[] | .name + " " + .url' 2>/dev/null)"; then
	expected="$(grep -o '"name":"[^"]*","url":"[^"]*"' "$dir/assets-links.json" |
		sed 's/^"name":"\([^"]*\)","url":"\([^"]*\)"$/\1 \2/' | sort)"
	[ -n "$expected" ] || die "no asset links parsed from $dir/assets-links.json"
	actual="$(printf '%s\n' "$existing" | sort)"
	[ "$expected" = "$actual" ] || die "release $tag already exists with different asset links"
	printf '== release %s already exists with matching asset links; nothing to do\n' "$tag" >&2
	exit 0
fi

glab release create "$tag" \
	--repo "$CI_PROJECT_URL" \
	--ref "$CI_COMMIT_SHA" \
	--name "Arcane Uplink $tag" \
	--notes-file "$dir/notes.md" \
	--assets-links "$(cat "$dir/assets-links.json")" \
	--no-update || die "glab release create $tag failed"

glab release view "$tag" --repo "$CI_PROJECT_URL" >/dev/null || die "release $tag not readable after creation"
printf '== created release %s at %s\n' "$tag" "$CI_COMMIT_SHA" >&2
