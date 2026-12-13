#!/usr/bin/env bash
# Fails when a file in <dist-dir> exceeds its ceiling in
# artifact-size-ceilings.txt, has no ceiling, or the directory exceeds @total.
#
# Usage: scripts/ci/check-artifact-sizes.sh <dist-dir>
# Env: ARTIFACT_CEILINGS overrides the ceilings file.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/ci/lib.sh
. "$here/lib.sh"

dist="${1:?usage: check-artifact-sizes.sh <dist-dir>}"
ceilings="${ARTIFACT_CEILINGS:-$here/artifact-size-ceilings.txt}"
[[ -d "$dist" ]] || ci_die "not a directory: $dist"
ci_require_file "$ceilings"

globs=()
limits=()
total_limit=""
while read -r glob limit _; do
	[[ -z "$glob" || "$glob" == \#* ]] && continue
	[[ "$limit" =~ ^[0-9]+$ ]] || ci_die "bad ceiling line in $ceilings: $glob $limit"
	if [[ "$glob" == "@total" ]]; then
		total_limit="$limit"
	else
		globs+=("$glob")
		limits+=("$limit")
	fi
done <"$ceilings"

failed=0
total=0
for f in "$dist"/*; do
	[[ -f "$f" ]] || continue
	name="$(basename "$f")"
	size="$(stat -c %s "$f")"
	total=$((total + size))
	limit=""
	for i in "${!globs[@]}"; do
		# shellcheck disable=SC2053
		if [[ "$name" == ${globs[$i]} ]]; then
			limit="${limits[$i]}"
			break
		fi
	done
	if [[ -z "$limit" ]]; then
		printf 'ERROR: %s has no size ceiling in %s\n' "$name" "$ceilings" >&2
		failed=1
	elif ((size > limit)); then
		printf 'ERROR: %s is %d bytes, over its ceiling of %d\n' "$name" "$size" "$limit" >&2
		failed=1
	fi
done
if [[ -n "$total_limit" ]] && ((total > total_limit)); then
	printf 'ERROR: %s totals %d bytes, over the ceiling of %d\n' "$dist" "$total" "$total_limit" >&2
	failed=1
fi
[[ $failed -eq 0 ]] || exit 1
ci_log "artifact sizes: $total bytes in $dist within ceilings"
