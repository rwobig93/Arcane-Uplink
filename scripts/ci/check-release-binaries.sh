#!/usr/bin/env bash
# Release guard: fails when a built binary or archive contains a dev-only
# marker string from release-markers.txt. Files are scanned raw; .tar.gz files
# are decompressed on the fly. Installers that compress their payload (deb,
# rpm, AppImage, NSIS) are only meaningful when the unpacked binaries are
# scanned, so the build scripts run this on target/release before packaging.
#
# Usage: scripts/ci/check-release-binaries.sh <file-or-dir>...
# Env: RELEASE_MARKERS overrides the marker list file.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/ci/lib.sh
. "$here/lib.sh"

markers_file="${RELEASE_MARKERS:-$here/release-markers.txt}"
[[ $# -gt 0 ]] || ci_die "usage: check-release-binaries.sh <file-or-dir>..."
ci_require_file "$markers_file"

patterns="$(mktemp)"
trap 'rm -f "$patterns"' EXIT
# A CR from a Windows checkout would be part of every marker and match nothing.
tr -d '\r' <"$markers_file" | grep -v -e '^[[:space:]]*#' -e '^[[:space:]]*$' >"$patterns" || true
[[ -s "$patterns" ]] || ci_die "no markers in $markers_file"

files=()
for target in "$@"; do
	if [[ -d "$target" ]]; then
		while IFS= read -r -d '' f; do files+=("$f"); done < <(find "$target" -type f ! -name '*.sha256' ! -name '*.sig' -print0)
	elif [[ -f "$target" ]]; then
		files+=("$target")
	else
		ci_die "not a file or directory: $target"
	fi
done
[[ ${#files[@]} -gt 0 ]] || ci_die "nothing to scan under: $*"

failed=0
for f in "${files[@]}"; do
	if [[ "$f" == *.tar.gz ]]; then
		hits="$(gzip -dc -- "$f" | grep -a -o -F -f "$patterns" | sort -u || true)"
	else
		hits="$(grep -a -o -F -f "$patterns" -- "$f" | sort -u || true)"
	fi
	if [[ -n "$hits" ]]; then
		printf 'ERROR: %s contains dev-only marker(s): %s\n' "$f" "$(tr '\n' ' ' <<<"$hits")" >&2
		failed=1
	fi
done
[[ $failed -eq 0 ]] || exit 1
ci_log "release guard: ${#files[@]} file(s) free of dev-only markers"
