#!/usr/bin/env bash
# CI release:publish helper: writes the complete corresponding source of the
# bundled PawnIO components (GPL-2.0) into <dist-dir> as the archives named by
# ci_release_sources. GitHub tag archives omit git submodules (PawnIO uses
# PawnPP), so each tag is cloned with its submodules, the checkout is asserted
# to be the pinned commit, and a reproducible tarball is built from it (no .git,
# sorted names, commit-time mtime, root ownership, no gzip header timestamp), so
# a retried release regenerates byte-identical files.
#
# Usage: scripts/ci/release-pawnio-sources.sh <dist-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/ci/lib.sh
. "$repo_root/scripts/ci/lib.sh"

dist="${1:?usage: release-pawnio-sources.sh <dist-dir>}"
mkdir -p "$dist"
dist="$(cd "$dist" && pwd)"

# name|repository|tag|full commit sha the tag must resolve to
sources=(
	"PawnIO-2.2.0|namazso/PawnIO|2.2.0|5cdf470831fdfff3f7f1d06363ca6b230f3bf35a"
	"PawnIO.Modules-0.2.12|namazso/PawnIO.Modules|0.2.12|40a95f0c812b09f78e05b2d5aa4614cbcef67b0a"
)

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
umask 022

for entry in "${sources[@]}"; do
	IFS='|' read -r name repo tag sha <<<"$entry"
	archive="$name-source.tar.gz"
	ci_log "fetching $repo@$tag"
	git -c core.autocrlf=false clone --quiet --depth 1 --branch "$tag" --recurse-submodules --shallow-submodules \
		"https://github.com/$repo.git" "$work/$name" || ci_die "clone of $repo@$tag failed"
	head="$(git -C "$work/$name" rev-parse HEAD)"
	[[ "$head" == "$sha" ]] || ci_die "$repo@$tag resolved to $head, expected pinned $sha"
	mtime="$(git -C "$work/$name" log -1 --format=%ct)"
	tar --create --format=gnu --sort=name --mtime="@$mtime" --owner=0 --group=0 --numeric-owner \
		--exclude=.git -C "$work" "$name" | gzip -n -9 >"$dist/$archive"
	ci_require_file "$dist/$archive"
	ci_log "wrote $archive ($(sha256sum "$dist/$archive" | cut -d' ' -f1))"
done
