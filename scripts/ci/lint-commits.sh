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

range="$CI_MERGE_REQUEST_DIFF_BASE_SHA..$CI_COMMIT_SHA"
ci_log "linting $range and MR title: $title"
cargo xtask version lint "$range" --title "$title" ||
	ci_die "non-Conventional commit subject(s) or MR title - see CONTRIBUTING.md \"Conventional Commits\""
