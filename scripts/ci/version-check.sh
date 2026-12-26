#!/usr/bin/env bash
# CI version:check (merge requests): every declared version agrees
# (`cargo xtask version check`), and the release notes this merge would
# publish render with git-cliff and cliff.toml (`cargo xtask version notes`),
# so a broken changelog config or template fails before it reaches main. Their
# `--summary` form must be free of Markdown: the app shows it as plain text.
# Needs full history with tags (GIT_DEPTH: "0"; tags fetched here). Prints the
# rendered notes to the job log.
#
# Usage: scripts/ci/version-check.sh
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

ci_require_release_history
cargo xtask version check || ci_die "cargo xtask version check failed"

notes="$(cargo xtask version notes)" || ci_die "cargo xtask version notes failed - check cliff.toml"
[[ -n "$notes" ]] || ci_die "cargo xtask version notes printed nothing"
ci_log "release notes this merge would publish:"
printf '%s\n' "$notes"
summary="$(cargo xtask version notes --summary https://release.invalid)" || ci_die "cargo xtask version notes --summary failed"
[[ "$summary" != *'**'* && "$summary" != *']('* ]] ||
	ci_die "the latest.json summary holds Markdown - UpdateSummary (xtask/src/changelog.rs) and cliff.toml disagree: $summary"
