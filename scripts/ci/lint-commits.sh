#!/usr/bin/env bash
# CI commits:conventional (item 11-2): Conventional Commits gate for MRs.
# Lints CI_MERGE_REQUEST_DIFF_BASE_SHA..CI_COMMIT_SHA (commits before the MR
# base are exempt) plus the MR title, which is the squash commit subject on
# main. A leading draft marker ("Draft:", "[Draft]", "(Draft)") is stripped
# first - GitLab removes it before the merge.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

ci_require_env CI_MERGE_REQUEST_DIFF_BASE_SHA "MR pipelines only"
ci_require_env CI_COMMIT_SHA
ci_require_env CI_MERGE_REQUEST_TITLE "MR pipelines only"

git cat-file -e "$CI_MERGE_REQUEST_DIFF_BASE_SHA^{commit}" 2>/dev/null ||
	ci_die "MR base $CI_MERGE_REQUEST_DIFF_BASE_SHA not in the clone - set GIT_DEPTH: \"0\" on this job"

title="$CI_MERGE_REQUEST_TITLE"
shopt -s nocasematch
if [[ "$title" =~ ^[[:space:]]*(draft:|\[draft\]|\(draft\))[[:space:]]*(.*)$ ]]; then
	title="${BASH_REMATCH[2]}"
	ci_log "stripped draft marker from the MR title"
fi
shopt -u nocasematch

# History up to the first release branch tip predates the Conventional Commits
# gate; when that tip lies inside the MR range, lint only what follows it.
conventional_since="9a0d2f0135fedb498d96e6f0f09db4ca1c6c8a62"
start="$CI_MERGE_REQUEST_DIFF_BASE_SHA"
if git cat-file -e "$conventional_since^{commit}" 2>/dev/null &&
	git merge-base --is-ancestor "$CI_MERGE_REQUEST_DIFF_BASE_SHA" "$conventional_since" &&
	git merge-base --is-ancestor "$conventional_since" "$CI_COMMIT_SHA"; then
	start="$conventional_since"
	ci_log "commits up to $conventional_since predate the gate and are exempt"
fi
# Published before the gate could catch it (its subject is a trailer line); it
# cannot be reworded without rewriting shared history, so it is linted around.
exempt_commit="e5cd0d443a64d59cd4a06959e4c944f94f01fd3f"
ranges=("$start..$CI_COMMIT_SHA")
if git cat-file -e "$exempt_commit^{commit}" 2>/dev/null &&
	git merge-base --is-ancestor "$start" "$exempt_commit" &&
	git merge-base --is-ancestor "$exempt_commit" "$CI_COMMIT_SHA" &&
	[ "$start" != "$exempt_commit" ]; then
	ranges=("$start..$exempt_commit^" "$exempt_commit..$CI_COMMIT_SHA")
	ci_log "commit $exempt_commit is exempt"
fi
ci_log "linting ${ranges[*]} and MR title: $title"
for range in "${ranges[@]}"; do
	cargo xtask version lint "$range" --title "$title" ||
		ci_die "non-Conventional commit subject(s) or MR title - see CONTRIBUTING.md \"Conventional Commits\""
done
