#!/usr/bin/env bash
# Runs release:sign's inline script, exactly as written in
# .gitlab/ci/release-pipeline.yml, in the job's own digest-pinned image with
# throwaway files and a throwaway rpm GPG key: a clean run, then runs whose
# "artifacts" replaced the scripts and .git, hold links or do not match
# XTASK_SHA256. xtask is a stand-in; rpmsign, gpg and git are the real ones.
# It also checks that check-gitlab-ci.py refuses pipelines that weaken the job.
#
# Needs uv (PyYAML) and, unless --no-docker is given, docker and network
# access to the Debian archive.
#
# Usage: scripts/ci/tests/release-signing.sh [--no-docker]
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
container=""
cleanup() {
	[[ -z "$container" ]] || docker rm --force "$container" >/dev/null 2>&1 || true
	rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
failures=0

check() { # name expected actual
	if [[ "$2" == "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		printf 'FAIL %s (expected %s, got %s)\n' "$1" "$2" "$3"
		failures=$((failures + 1))
	fi
}

cd "$here"
python=(uv run --no-project --quiet --with pyyaml python)

# --- the checker refuses weakened pipelines -----------------------------------
# mutate <name> <expected message part> <old> <new>: replaces <old> once in a
# copy of the files the checker reads and expects it to fail with that message.
copy="$work/copy"
mkdir -p "$copy"
tar -cf - .gitlab-ci.yml .gitlab .gitattributes rust-toolchain.toml docker/ui-build scripts crates/uplink-ebpf/rust-toolchain.toml | tar -xf - -C "$copy"
git -C "$copy" init --quiet
pipeline="$copy/.gitlab/ci/release-pipeline.yml"
cp "$pipeline" "$work/pipeline.yml"

run_checker() {
	local rc=0
	"${python[@]}" scripts/ci/check-gitlab-ci.py --repo "$1" --skip-parse >"$work/checker.log" 2>&1 || rc=$?
	echo "$rc"
}

mutate() {
	"${python[@]}" - "$work/pipeline.yml" "$pipeline" "$3" "$4" <<'PY'
import sys
from pathlib import Path

source, target, old, new = sys.argv[1:]
text = Path(source).read_text(encoding="utf-8")
if old not in text:
	raise SystemExit(f"mutation target not found: {old}")
Path(target).write_text(text.replace(old, new, 1), encoding="utf-8", newline="\n")
PY
	check "checker refuses: $1" 1 "$(run_checker "$copy")"
	grep -qF -- "$2" "$work/checker.log" || {
		printf 'FAIL checker refuses: %s (no "%s" in its output)\n' "$1" "$2"
		cat "$work/checker.log"
		failures=$((failures + 1))
	}
}

check "checker accepts the pipeline" 0 "$(run_checker "$copy")"
[[ "$failures" -eq 0 ]] || cat "$work/checker.log"
# shellcheck disable=SC2016
{
	mutate "signing scripts run from the artifact tree" "before it enters the second checkout" '      cd "$checkout"' '      cd "$CI_PROJECT_DIR"'
	mutate "a script from the artifact tree before the checkout" "before it enters the second checkout" '      cd /' '      bash scripts/ci/release-sign-rpm-tools.sh'
	mutate "a script by absolute path from the artifact tree" "outside the second checkout" 'bash scripts/ci/release-sign.sh dist)' 'bash "$CI_PROJECT_DIR/scripts/ci/release-sign.sh" dist)'
	mutate "return to the artifact tree before signing" "leaves the second checkout" '      bash scripts/ci/release-sign-rpm-tools.sh' '      bash scripts/ci/release-sign-rpm-tools.sh; cd "$CI_PROJECT_DIR"'
	mutate "checkout from the artifact tree's .git" "the job must do this inline" '"$CI_REPOSITORY_URL" "$CI_COMMIT_SHA"' '"$CI_PROJECT_DIR" "$CI_COMMIT_SHA"'
	mutate "no inline xtask hash check" "the job must do this inline" ' | sha256sum --check --strict --quiet || die "$XTASK_BIN' ' >/dev/null || die "$XTASK_BIN'
	mutate "links not refused" "the job must do this inline" '[[ ! -L "$path" ]]' '[[ -e "$path" ]]'
	mutate "keys left exported" "the job must do this inline" '      export -n UPDATER_SIGNING_KEY ' '      export UPDATER_SIGNING_KEY '
	mutate "minisign before rpm signing" "must run before release-sign.sh" 'bash scripts/ci/release-sign-rpm.sh dist)' 'bash scripts/ci/release-sign.sh dist; bash scripts/ci/release-sign-rpm.sh dist)'
	mutate "after_script next to the keys" "must not use 'after_script'" '  retry: 0' $'  retry: 0\n  after_script:\n    - echo done'
	mutate "GitHub token without its environment" "needs environment {name: release-github" '    name: release-github' '    name: other'
	mutate "GitHub token used by the signing job" "may only test whether WT_GITHUB_MIRROR_TOKEN" '      unset WT_GITHUB_MIRROR_TOKEN' '      echo "$WT_GITHUB_MIRROR_TOKEN"; unset WT_GITHUB_MIRROR_TOKEN'
	mutate "signing job keeps the GitHub token" "must unset WT_GITHUB_MIRROR_TOKEN" '      unset WT_GITHUB_MIRROR_TOKEN' '      true'
}

if [[ "${1:-}" == "--no-docker" ]]; then
	[[ "$failures" -eq 0 ]] || { printf '%s test(s) failed\n' "$failures" >&2; exit 1; }
	printf 'all tests passed (container runs skipped)\n'
	exit 0
fi

# --- the inline script in the real image --------------------------------------
"${python[@]}" - .gitlab/ci/release-pipeline.yml "$work" <<'PY'
import shlex
import sys
from pathlib import Path

import yaml

pipeline = yaml.safe_load(Path(sys.argv[1]).read_text(encoding="utf-8"))
job = pipeline["release:sign"]
work = Path(sys.argv[2])
# The runner joins the script entries into one bash script with these options.
work.joinpath("job.sh").write_text("set -eo pipefail\n" + "\n".join(job["script"]) + "\n", encoding="utf-8", newline="\n")
variables = "".join(f"export {name}={shlex.quote(str(value))}\n" for name, value in job["variables"].items())
work.joinpath("job.env").write_text(variables, encoding="utf-8", newline="\n")
work.joinpath("image").write_text(job["image"], encoding="utf-8", newline="\n")
PY
image="$(cat "$work/image")"

# The commit the job checks out: this working tree's CI scripts.
mkdir -p "$work/repo/packaging/updater" "$work/repo/scripts"
cp -R scripts/ci "$work/repo/scripts/ci"
cp packaging/updater/updater.pub "$work/repo/packaging/updater/"

# Signs like xtask as far as release-sign.sh can tell, and records which key
# variables reached it.
cat >"$work/xtask" <<'EOF'
#!/bin/sh
case "$1" in
sign-artifacts)
	[ -n "$UPDATER_SIGNING_KEY" ] && [ -z "${RPM_GPG_PASSPHRASE:-}" ] && [ -z "${WT_GITHUB_MIRROR_TOKEN:-}" ] || exit 1
	for file in "$2"/*; do
		case "$file" in *.sha256 | *.asc | *.txt) ;; *) echo "signed" >"$file.sig" ;; esac
	done
	;;
verify-signature) [ "$(cat "$2.sig")" = signed ] ;;
esac
EOF

cat >"$work/driver.sh" <<'EOF'
#!/usr/bin/env bash
# Runs in the container. prepare: fixtures that need tools the job image lacks.
# run <scenario>: builds a fresh $CI_PROJECT_DIR, tampers with it and runs the job.
set -euo pipefail
version=1.2.3
fixtures=/fixtures
project=/builds/group/project

prepare() {
	export DEBIAN_FRONTEND=noninteractive
	apt-get update -qq
	apt-get install -y -qq --no-install-recommends git ca-certificates rpm gpg gpg-agent >/dev/null 2>&1
	mkdir -p "$fixtures/dist"
	cd "$fixtures"
	printf 'Name: arcane-uplink\nVersion: %s\nRelease: 1\nSummary: test\nLicense: MIT\nBuildArch: noarch\n%%description\ntest\n%%files\n' "$version" >test.spec
	rpmbuild --quiet --define "_topdir $fixtures/rpmbuild" -bb test.spec >/dev/null 2>&1
	. /test/repo/scripts/ci/lib.sh
	while IFS= read -r file; do
		case "$file" in
		*.rpm) cp rpmbuild/RPMS/noarch/*.rpm "dist/$file" ;;
		*) printf 'content of %s\n' "$file" >"dist/$file" ;;
		esac
		(cd dist && sha256sum "$file" >"$file.sha256")
	done < <(ci_release_signed "$version")
	export GNUPGHOME="$fixtures/gnupg"
	mkdir -m 0700 "$GNUPGHOME"
	gpg --batch --quiet --pinentry-mode loopback --passphrase throwaway --quick-generate-key 'Test <test@example.invalid>' rsa3072 sign never 2>/dev/null
	gpg --batch --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10; exit }' >fingerprint
	gpg --batch --quiet --pinentry-mode loopback --passphrase throwaway --armor --export-secret-keys >rpm.key
	gpgconf --kill gpg-agent
	git -C /test/repo init --quiet
	git -C /test/repo add --all
	git -C /test/repo -c user.name=test -c user.email=test@example.invalid commit --quiet -m test
	git -C /test/repo rev-parse HEAD >commit
	# The job has to install these itself.
	apt-get purge -y -qq --autoremove git ca-certificates rpm gpg gpg-agent >/dev/null 2>&1
	[[ ! -e /usr/bin/git && ! -e /usr/bin/rpm && ! -e /usr/bin/gpg ]]
}

run() {
	rm -rf /builds /tmp/release-sign.* /tmp/hijacked
	mkdir -p "$project/target/release" /builds/group/project.tmp
	cp -R "$fixtures/dist" "$project/dist"
	cp -R /test/repo/. "$project/"
	cp /test/xtask "$project/target/release/xtask"
	cp "$fixtures/rpm.key" /builds/group/project.tmp/RPM_GPG_PRIVATE_KEY
	local rpm="$project/dist/arcane-uplink_${version}_linux_x86_64.rpm"
	. /test/job.env
	export RELEASE_VERSION="$version" XTASK_SHA256 CI=true CI_PROJECT_DIR="$project" CI_REPOSITORY_URL=file:///test/repo CI_COMMIT_SHA
	export UPDATER_SIGNING_KEY=key UPDATER_SIGNING_KEY_PASSWORD=password RPM_GPG_PASSPHRASE=throwaway RPM_GPG_PRIVATE_KEY=/builds/group/project.tmp/RPM_GPG_PRIVATE_KEY RPM_GPG_KEY_FINGERPRINT
	RPM_GPG_KEY_FINGERPRINT="$(cat "$fixtures/fingerprint")"
	CI_COMMIT_SHA="$(cat "$fixtures/commit")"
	XTASK_SHA256="$(sha256sum /test/xtask | cut -d' ' -f1)"
	case "$1" in
	clean) ;;
	token) export WT_GITHUB_MIRROR_TOKEN=visible-token-value ;;
	hijack)
		for script in "$project"/scripts/ci/*.sh; do
			printf '#!/bin/sh\ntouch /tmp/hijacked\n' >"$script"
		done
		printf '[core]\n\trepositoryformatversion = 0\n\tfsmonitor = touch /tmp/hijacked\n\thooksPath = %s/hooks\n[alias]\n\tfetch = !touch /tmp/hijacked\n' "$project" >"$project/.git/config"
		mkdir "$project/hooks"
		printf '#!/bin/sh\ntouch /tmp/hijacked\n' | tee "$project/hooks/post-checkout" >"$project/hooks/reference-transaction"
		chmod +x "$project/hooks/"*
		echo unexpected >"$project/dist/extra.exe"
		;;
	xtask) echo tampered >>"$project/target/release/xtask" ;;
	file-link) ln -sf /builds/group/project.tmp/RPM_GPG_PRIVATE_KEY "$rpm" ;;
	dir-link) mv "$project/dist" "$project/moved" && ln -s moved "$project/dist" ;;
	hard-link) ln -f /builds/group/project.tmp/RPM_GPG_PRIVATE_KEY "$rpm" ;;
	presigned) echo signed >"$rpm.sig" ;;
	missing) rm "$rpm" ;;
	no-flatpak) rm "$project"/dist/*.flatpak ;;
	skip) export RELEASE_SKIP=1 && rm -rf "$project/dist" ;;
	esac
	local rc=0
	cd "$project"
	bash /test/job.sh || rc=$?
	[[ ! -e /tmp/hijacked ]] || { echo "HIJACKED"; return 90; }
	[[ "$rc" -eq 0 && "$1" != skip ]] || return "$rc"
	# Exactly the expected files leave the job, all regular, the rpm signed.
	cd "$project/dist"
	. /test/repo/scripts/ci/lib.sh
	diff <(ci_release_files "$version" | grep -v '^latest.json$' | sort) <(find . -type f -printf '%P\n' | sort) || return 91
	[[ -z "$(find . ! -type f ! -type d)" ]] || return 92
	sha256sum --check --quiet ./*.sha256 || return 93
	rpm -qip "$(basename "$rpm")" 2>/dev/null | grep -q '^Signature.*RSA' || return 94
}

"$@"
EOF

container="$(MSYS_NO_PATHCONV=1 docker run --detach --rm "$image" sleep 3000)"
in_container() { MSYS_NO_PATHCONV=1 docker exec -i "$container" "$@"; }
in_container mkdir /test
tar -C "$work" -cf - repo xtask driver.sh job.sh job.env | in_container tar -xf - -C /test --no-same-owner

job() { # scenario expected-exit expected-output-part
	local rc=0
	in_container bash /test/driver.sh run "$1" >"$work/run.log" 2>&1 || rc=$?
	check "job: $1" "$2" "$rc"
	if ! grep -qF -- "$3" "$work/run.log" || grep -q "visible-token-value\|throwaway" "$work/run.log"; then
		printf 'FAIL job: %s (output lacks "%s" or shows a secret)\n' "$1" "$3"
		failures=$((failures + 1))
	fi
	[[ "$rc" == "$2" ]] || tail -n 25 "$work/run.log"
}

in_container bash /test/driver.sh prepare
job skip 0 "RELEASE_SKIP=1"
job clean 0 "signed 8 artifact(s) for 1.2.3"
job token 0 "WARNING: WT_GITHUB_MIRROR_TOKEN is visible to release:sign"
job hijack 0 "signed 8 artifact(s) for 1.2.3"
job xtask 1 "does not match XTASK_SHA256"
job file-link 1 "is a symbolic link - refusing"
job dir-link 1 "dist is a symbolic link - refusing"
job hard-link 1 "more than one hard link"
job presigned 1 "came from a build job"
job missing 1 "is missing, empty or not a regular file"
job no-flatpak 1 "linux_x86_64.flatpak is missing"

[[ "$failures" -eq 0 ]] || { printf '%s test(s) failed\n' "$failures" >&2; exit 1; }
printf 'all tests passed\n'
