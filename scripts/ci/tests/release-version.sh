#!/usr/bin/env bash
# Tests release-version.sh decisions and the child pipeline config its --plan
# mode writes, in a throwaway git repository with a local bare origin and a
# fake `cargo` on PATH. No network, no changes to this repository.
#
# Usage: scripts/ci/tests/release-version.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

fail() {
	printf 'FAIL %s\n' "$1"
	failures=$((failures + 1))
}

check() { # name expected-exit actual-exit
	if [[ "$2" -eq "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		fail "$1 (expected exit $2, got $3)"
	fi
}

# cargo: `xtask version current` prints $FAKE_CURRENT; `xtask version next`
# prints $FAKE_NEXT and exits $FAKE_NEXT_STATUS.
bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/cargo" <<'EOF'
#!/bin/sh
case "$1 $2 $3" in
	"xtask version current") printf '%s\n' "$FAKE_CURRENT" ;;
	"xtask version next")
		printf '%s\n' "$FAKE_NEXT"
		exit "$FAKE_NEXT_STATUS"
		;;
	*) exit 64 ;;
esac
EOF
chmod +x "$bin/cargo"
export PATH="$bin:$PATH"

export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid
repo="$work/repo"
origin="$work/origin.git"
git init --quiet --bare "$origin"
git init --quiet "$repo"
git -C "$repo" config core.autocrlf false
mkdir -p "$repo/scripts/ci" "$repo/.gitlab/ci"
cp "$here/scripts/ci/release-version.sh" "$here/scripts/ci/lib.sh" "$repo/scripts/ci/"
cp "$here/.gitlab/ci/release-pipeline.yml" "$here/.gitlab/ci/release-skip.yml" "$repo/.gitlab/ci/"
git -C "$repo" add -A
git -C "$repo" commit --quiet -m "feat: first"
git -C "$repo" tag v1.0.0
git -C "$repo" commit --quiet --allow-empty -m "feat: second"
git -C "$repo" remote add origin "$origin"
git -C "$repo" push --quiet origin HEAD:refs/heads/main --tags

env_file="$work/release.env"
child="$work/child.yml"

# run <args...> - runs release-version.sh; sets rc. Extra VAR=value words
# before the args go to env.
run() {
	local vars=()
	while [[ $# -gt 0 && "$1" == *=* ]]; do
		vars+=("$1")
		shift
	done
	rm -f "$env_file" "$child"
	set +e
	env -u GITLAB_CI -u UPDATER_SIGNING_KEY -u UPDATER_SIGNING_KEY_PASSWORD -u TAURI_SIGNING_PRIVATE_KEY -u TAURI_SIGNING_PRIVATE_KEY_PASSWORD -u RPM_GPG_PRIVATE_KEY -u RPM_GPG_PASSPHRASE \
		CI_COMMIT_SHA=abc FAKE_CURRENT=1.0.0 FAKE_NEXT=1.1.0 FAKE_NEXT_STATUS=0 "${vars[@]}" \
		bash "$repo/scripts/ci/release-version.sh" "$@" >"$work/log" 2>&1
	rc=$?
	set -e
}

has_line() { # file line
	[[ -f "$1" ]] && grep -qxF -- "$2" "$1"
}

expect_skip_child() { # name
	has_line "$child" "  - local: .gitlab/ci/release-skip.yml" || fail "$1: child config does not include release-skip.yml"
	! grep -qF "release-pipeline.yml" "$child" 2>/dev/null || fail "$1: skip emitted the real release child config"
	has_line "$env_file" "RELEASE_SKIP=1" || fail "$1: dotenv lacks RELEASE_SKIP=1"
	! grep -q '^RELEASE_TAG=' "$env_file" 2>/dev/null || fail "$1: skip dotenv sets RELEASE_TAG"
}

expect_release_child() { # name tag
	has_line "$child" "  - local: .gitlab/ci/release-pipeline.yml" || fail "$1: child config does not include release-pipeline.yml"
	! grep -qF "release-skip.yml" "$child" 2>/dev/null || fail "$1: release emitted the skip child config"
	has_line "$env_file" "RELEASE_SKIP=0" || fail "$1: dotenv lacks RELEASE_SKIP=0"
	has_line "$env_file" "RELEASE_TAG=$2" || fail "$1: dotenv lacks RELEASE_TAG=$2"
}

run FAKE_NEXT= FAKE_NEXT_STATUS=3 "$env_file" --plan "$child"
check "plan: nothing release-worthy skips" 0 "$rc"
expect_skip_child "plan: nothing release-worthy"
has_line "$env_file" "RELEASE_VERSION=1.0.0" || fail "plan: skip dotenv lacks the declared version"

run "$env_file" --plan "$child"
check "plan: releasable commit releases" 0 "$rc"
expect_release_child "plan: releasable commit" v1.1.0

run FAKE_NEXT=1.0.0 "$env_file" --plan "$child"
check "plan: next not above the highest tag skips" 0 "$rc"
expect_skip_child "plan: next not above the highest tag"

git -C "$repo" tag v1.0.1
run "$env_file" --plan "$child"
check "plan: HEAD already in a tag skips" 0 "$rc"
expect_skip_child "plan: HEAD already in a tag"
git -C "$repo" tag -d v1.0.1 >/dev/null

# v1.1.0 created on origin after this job fetched its tags.
git -C "$repo" push --quiet origin HEAD:refs/tags/v1.1.0
run "$env_file" --plan "$child"
check "plan: tag already on origin defers to release:version" 0 "$rc"
expect_release_child "plan: tag already on origin" v1.1.0

run "$env_file"
check "version: tag already on origin fails" 1 "$rc"
git -C "$repo" push --quiet origin :refs/tags/v1.1.0

run "$env_file"
check "version: releasable commit releases" 0 "$rc"
has_line "$env_file" "RELEASE_TAG=v1.1.0" || fail "version: dotenv lacks RELEASE_TAG=v1.1.0"
[[ ! -e "$child" ]] || fail "version: wrote a child config without --plan"

run FAKE_NEXT_STATUS=1 "$env_file" --plan "$child"
check "plan: xtask failure fails" 1 "$rc"
[[ ! -e "$child" && ! -e "$child.tmp" ]] || fail "plan: failure left a child config"

run "$env_file" --plan
check "plan: missing child file argument fails" 1 "$rc"

run TAURI_SIGNING_PRIVATE_KEY=x "$env_file" --plan "$child"
check "plan: visible signing key fails" 1 "$rc"
[[ ! -e "$child" ]] || fail "plan: visible signing key left a child config"

# A `Release-As: 1.0.0` commit on top of v0.5.0 plans v1.0.0 (xtask picks the
# version; the script only requires it to be above the highest tag).
git -C "$repo" tag -d v1.0.0 >/dev/null
git -C "$repo" push --quiet origin :refs/tags/v1.0.0
git -C "$repo" tag v0.5.0 HEAD~1
git -C "$repo" push --quiet origin refs/tags/v0.5.0
git -C "$repo" commit --quiet --allow-empty -m "chore: cut 1.0.0" -m "Release-As: 1.0.0"
run FAKE_CURRENT=0.5.0 FAKE_NEXT=1.0.0 "$env_file" --plan "$child"
check "plan: Release-As 1.0.0 above v0.5.0 releases" 0 "$rc"
expect_release_child "plan: Release-As 1.0.0" v1.0.0

[[ "$failures" -eq 0 ]] || { printf '%s test(s) failed\n' "$failures" >&2; exit 1; }
printf 'all tests passed\n'
