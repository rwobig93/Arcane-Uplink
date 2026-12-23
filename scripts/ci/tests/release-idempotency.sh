#!/usr/bin/env bash
# Tests release-create.sh and release-publish.sh retry behaviour with fake
# glab, git and curl executables on PATH, then runs release-github.sh's cases
# (scripts/ci/tests/release-github.sh: fake git and a fake GitHub API).
# No network, no repository changes.
#
# Usage: scripts/ci/tests/release-idempotency.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

check() { # name expected-exit actual-exit
	if [[ "$2" -eq "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		printf 'FAIL %s (expected exit %s, got %s)\n' "$1" "$2" "$3"
		failures=$((failures + 1))
	fi
}

bin="$work/bin"
mkdir -p "$bin"

# glab: `release view` prints $FAKE_GLAB_VIEW and exits $FAKE_GLAB_VIEW_STATUS;
# `release create` is recorded in $FAKE_GLAB_LOG.
cat >"$bin/glab" <<'EOF'
#!/bin/sh
case "$1 $2" in
	"release view")
		[ "${FAKE_GLAB_VIEW_STATUS:-1}" = "0" ] || [ -s "$FAKE_GLAB_LOG" ] || exit 1
		printf '%s\n' "$FAKE_GLAB_VIEW"
		;;
	"release create") echo created >>"$FAKE_GLAB_LOG" ;;
esac
EOF

# git: only `ls-remote` is used; exit $FAKE_GIT_LSREMOTE.
cat >"$bin/git" <<'EOF'
#!/bin/sh
exit "${FAKE_GIT_LSREMOTE:-2}"
EOF

# curl: uploads are recorded in $FAKE_CURL_LOG; downloads cat $FAKE_REMOTE/<name>.
cat >"$bin/curl" <<'EOF'
#!/bin/sh
upload=0
for arg in "$@"; do
	[ "$arg" = "--upload-file" ] && upload=1
	url="$arg"
done
name="${url##*/}"
if [ "$upload" = 1 ]; then
	echo "$name" >>"$FAKE_CURL_LOG"
else
	[ -f "$FAKE_REMOTE/$name" ] || exit 22
	cat "$FAKE_REMOTE/$name"
fi
EOF
chmod +x "$bin/glab" "$bin/git" "$bin/curl"
export PATH="$bin:$PATH"

# release-create.sh
rel="$work/release"
mkdir -p "$rel"
printf '[{"name":"a.deb","url":"https://x/a.deb","direct_asset_path":"/a.deb","link_type":"package"},{"name":"b.sig","url":"https://x/b.sig","direct_asset_path":"/b.sig","link_type":"other"}]\n' >"$rel/assets-links.json"
printf 'notes\n' >"$rel/notes.md"
export FAKE_GLAB_LOG="$work/glab.log"
create_env=(RELEASE_VERSION=1.2.3 GLAB_ENABLE_CI_AUTOLOGIN=true CI_PROJECT_URL=https://example/p CI_COMMIT_SHA=abc)

run_create() {
	: >"$FAKE_GLAB_LOG"
	set +e
	env "${create_env[@]}" "$@" sh "$here/scripts/ci/release-create.sh" "$rel" >/dev/null 2>&1
	rc=$?
	set -e
}

run_create FAKE_GLAB_VIEW_STATUS=0 "FAKE_GLAB_VIEW=b.sig https://x/b.sig
a.deb https://x/a.deb"
check "create: existing release with matching links exits 0" 0 "$rc"
[[ ! -s "$FAKE_GLAB_LOG" ]] || { echo "FAIL create: release create must not run"; failures=$((failures + 1)); }

run_create FAKE_GLAB_VIEW_STATUS=0 "FAKE_GLAB_VIEW=a.deb https://x/a.deb"
check "create: existing release with mismatching links fails" 1 "$rc"

run_create FAKE_GLAB_VIEW_STATUS=1
check "create: missing release is created" 0 "$rc"
[[ -s "$FAKE_GLAB_LOG" ]] || { echo "FAIL create: release create did not run"; failures=$((failures + 1)); }

# release-publish.sh runs from a copy of the repo scripts so its release-notes
# step can be stubbed.
repo="$work/repo"
mkdir -p "$repo/scripts/ci" "$work/dist" "$work/remote" "$work/out"
cp "$here/scripts/ci/release-publish.sh" "$here/scripts/ci/lib.sh" "$here/scripts/ci/check-release-binaries.sh" "$here/scripts/ci/release-markers.txt" "$repo/scripts/ci/"
printf '#!/bin/sh\nprintf notes >"$1"\n' >"$repo/scripts/ci/release-notes.sh"
# The sources helper clones from GitHub; the stub writes fixed archives.
cat >"$repo/scripts/ci/release-pawnio-sources.sh" <<'EOF'
#!/bin/sh
for f in PawnIO-2.2.0-source.tar.gz PawnIO.Modules-0.2.12-source.tar.gz; do
	printf 'source of %s\n' "$f" >"$1/$f"
done
EOF
export FAKE_CURL_LOG="$work/curl.log" FAKE_REMOTE="$work/remote"
version=1.2.3
# shellcheck source=scripts/ci/lib.sh
. "$here/scripts/ci/lib.sh"
while IFS= read -r file; do
	printf 'content of %s\n' "$file" >"$work/dist/$file"
done < <(ci_release_files "$version")
# release-publish.sh verifies the SBOM checksums, so they must be real (the .sig
# files come from ci_release_files above).
for sbom in $(ci_release_sboms "$version"); do
	(cd "$work/dist" && sha256sum "$sbom" >"$sbom.sha256")
done

run_publish() {
	: >"$FAKE_CURL_LOG"
	set +e
	env RELEASE_VERSION="$version" RELEASE_PACKAGE_NAME=pkg RELEASE_PROJECT_URL=https://example/p \
		CI_JOB_TOKEN=t CI_API_V4_URL=https://example/api CI_PROJECT_ID=1 "$@" \
		bash "$repo/scripts/ci/release-publish.sh" "$work/dist" "$work/out" >/dev/null 2>&1
	rc=$?
	set -e
}

run_publish FAKE_GIT_LSREMOTE=2
check "publish: new tag uploads" 0 "$rc"
[[ -s "$FAKE_CURL_LOG" ]] || { echo "FAIL publish: nothing uploaded"; failures=$((failures + 1)); }

for archive in $(ci_release_sources); do
	grep -qx "$archive" "$FAKE_CURL_LOG" || { echo "FAIL publish: $archive not uploaded"; failures=$((failures + 1)); }
	grep -q "\"name\":\"$archive\".*\"link_type\":\"other\"" "$work/out/assets-links.json" ||
		{ echo "FAIL publish: $archive not linked as other"; failures=$((failures + 1)); }
done

for sbom in $(ci_release_sboms "$version"); do
	grep -q "\"name\":\"$sbom\".*\"link_type\":\"other\"" "$work/out/assets-links.json" ||
		{ echo "FAIL publish: $sbom not linked as other"; failures=$((failures + 1)); }
	grep -qx "$sbom.sig" "$FAKE_CURL_LOG" || { echo "FAIL publish: $sbom.sig not uploaded"; failures=$((failures + 1)); }
done

cp "$work/dist/"* "$work/remote/"
run_publish FAKE_GIT_LSREMOTE=0
check "publish: existing tag with matching checksums skips" 0 "$rc"
[[ ! -s "$FAKE_CURL_LOG" ]] || { echo "FAIL publish: must not upload on retry"; failures=$((failures + 1)); }

printf 'different\n' >"$work/remote/latest.json"
run_publish FAKE_GIT_LSREMOTE=0
check "publish: existing tag with checksum mismatch fails" 1 "$rc"

rm "$work/remote/latest.json"
run_publish FAKE_GIT_LSREMOTE=0
check "publish: existing tag with missing package fails" 1 "$rc"

run_publish FAKE_GIT_LSREMOTE=128
check "publish: ls-remote failure fails" 1 "$rc"

sbom_first="$(ci_release_sboms "$version" | head -n 1)"
printf 'tampered\n' >"$work/dist/$sbom_first"
run_publish FAKE_GIT_LSREMOTE=2
check "publish: SBOM not matching its checksum fails" 1 "$rc"

# release-github.sh: fresh run, interrupted draft retry, tag at another commit,
# already published and the rest, against a stateful fake GitHub API.
set +e
bash "$here/scripts/ci/tests/release-github.sh"
rc=$?
set -e
check "github: release-github.sh cases" 0 "$rc"

[[ "$failures" -eq 0 ]] || { printf '%s test(s) failed\n' "$failures" >&2; exit 1; }
printf 'all tests passed\n'
