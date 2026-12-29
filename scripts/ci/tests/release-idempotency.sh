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

# git: only `ls-remote` is used; prints $FAKE_TAG_COMMIT as the tag's commit
# when set and exits $FAKE_GIT_LSREMOTE.
cat >"$bin/git" <<'EOF'
#!/bin/sh
[ -z "${FAKE_TAG_COMMIT:-}" ] || printf '%s\trefs/tags/v1.2.3\n' "$FAKE_TAG_COMMIT"
exit "${FAKE_GIT_LSREMOTE:-0}"
EOF

# curl: uploads are recorded in $FAKE_CURL_LOG and refused like a registry
# without duplicates when $FAKE_REMOTE holds the name; $FAKE_UPLOAD_LIMIT makes
# later uploads fail. Downloads copy $FAKE_REMOTE/<name> to --output and print
# the HTTP status, or $FAKE_CURL_STATUS when set.
cat >"$bin/curl" <<'EOF'
#!/bin/sh
upload=""
output=""
while [ $# -gt 0 ]; do
	case "$1" in
		--upload-file) upload="$2"; shift ;;
		--output) output="$2"; shift ;;
	esac
	url="$1"
	shift
done
name="${url##*/}"
if [ -n "$upload" ]; then
	[ ! -e "$FAKE_REMOTE/$name" ] || exit 22
	[ "$(wc -l <"$FAKE_CURL_LOG")" -lt "${FAKE_UPLOAD_LIMIT:-1000}" ] || exit 22
	cp "$upload" "$FAKE_REMOTE/$name"
	echo "$name" >>"$FAKE_CURL_LOG"
elif [ -n "${FAKE_CURL_STATUS:-}" ]; then
	printf '%s' "$FAKE_CURL_STATUS"
elif [ -f "$FAKE_REMOTE/$name" ]; then
	cp "$FAKE_REMOTE/$name" "$output"
	printf 200
else
	printf 404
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
		CI_JOB_TOKEN=t CI_API_V4_URL=https://example/api CI_PROJECT_ID=1 CI_COMMIT_SHA=abc "$@" \
		bash "$repo/scripts/ci/release-publish.sh" "$work/dist" "$work/out" >/dev/null 2>&1
	rc=$?
	set -e
}

uploads() { # expected number of uploads in the last run_publish
	local count
	count="$(wc -l <"$FAKE_CURL_LOG")"
	[[ "$count" -eq "$1" ]] || { echo "FAIL publish: expected $1 upload(s), got $count"; failures=$((failures + 1)); }
}
total="$( (ci_release_files "$version"; ci_release_sources) | wc -l)"

run_publish
check "publish: no tag, empty registry uploads" 0 "$rc"
uploads "$total"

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

flatpak="$(ci_release_flatpak "$version")"
grep -q "\"name\":\"$flatpak\".*\"link_type\":\"package\"" "$work/out/assets-links.json" ||
	{ echo "FAIL publish: $flatpak not linked as a package"; failures=$((failures + 1)); }

run_publish
check "publish: no tag, every file uploaded skips" 0 "$rc"
uploads 0

for missing in "$flatpak" "$flatpak.sig"; do
	mv "$work/dist/$missing" "$work/held"
	run_publish
	check "publish: without $missing fails" 1 "$rc"
	uploads 0
	mv "$work/held" "$work/dist/$missing"
done

run_publish FAKE_TAG_COMMIT=abc
check "publish: tag at this commit, every file uploaded skips" 0 "$rc"
uploads 0

rm "$work/remote/"*
run_publish FAKE_UPLOAD_LIMIT=4
check "publish: interrupted upload fails" 1 "$rc"
uploads 4
links_before="$(wc -c <"$work/out/assets-links.json")"
run_publish
check "publish: no tag, some files uploaded continues" 0 "$rc"
uploads "$((total - 4))"
[[ "$(wc -c <"$work/out/assets-links.json")" -eq "$links_before" ]] ||
	{ echo "FAIL publish: a continued run must link every file"; failures=$((failures + 1)); }

rm "$work/remote/latest.json"
run_publish FAKE_TAG_COMMIT=abc
check "publish: tag at this commit, one file missing uploads it" 0 "$rc"
uploads 1

rm "$work/remote/latest.json"
run_publish FAKE_TAG_COMMIT=def
check "publish: tag at another commit fails" 1 "$rc"
uploads 0

# The file that differs sorts last, so nothing may be uploaded before it is seen.
rm "$work/remote/"*
printf 'different\n' >"$work/remote/$(ci_release_sources | tail -n 1)"
run_publish
check "publish: no tag, different bytes in the registry fails" 1 "$rc"
uploads 0
rm "$work/remote/"*

run_publish FAKE_CURL_STATUS=503
check "publish: registry error fails" 1 "$rc"
uploads 0

run_publish FAKE_GIT_LSREMOTE=128
check "publish: ls-remote failure fails" 1 "$rc"
uploads 0

sbom_first="$(ci_release_sboms "$version" | head -n 1)"
printf 'tampered\n' >"$work/dist/$sbom_first"
run_publish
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
