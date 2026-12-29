#!/usr/bin/env bash
# Tests release-manifest.sh with a fake `cargo` that renders manifests from its
# arguments, so both the GitLab and the GitHub manifest are checked end to end.
#
# Usage: scripts/ci/tests/release-manifest.sh
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

check() { # name expected actual
	if [[ "$2" == "$3" ]]; then
		printf 'ok   %s\n' "$1"
	else
		printf 'FAIL %s (expected %s, got %s)\n' "$1" "$2" "$3"
		failures=$((failures + 1))
	fi
}

version="1.2.3"
gitlab="https://gitlab.example.test/group/proj"
github="https://github.com/rwobig93/Arcane-Uplink"

mkdir "$work/bin" "$work/dist"
cat >"$work/bin/cargo" <<'EOF'
#!/usr/bin/env bash
# Fake `cargo xtask`: only version notes and updater-manifest are emulated.
shift
sub="$1"
shift
if [[ "$sub" == "version" ]]; then
	while [[ $# -gt 0 ]]; do
		[[ "$1" == "--summary" ]] && echo "notes see $2"
		shift
	done
	exit 0
fi
while [[ $# -gt 0 ]]; do
	case "$1" in
	--version) v="$2" ;;
	--base-url) base="$2" ;;
	--out) out="$2" ;;
	--notes) notes="$2" ;;
	esac
	shift 2
done
[[ -n "${FAKE_BAD_BASE:-}" && "$base" == "$FAKE_BAD_BASE"* ]] && base="https://evil.example.test"
printf '{\n  "version": "%s",\n  "notes": "%s",\n  "platforms": {\n    "linux-x86_64": {"url": "%s/f.deb"}\n  }\n}\n' "$v" "$notes" "$base" >"$out"
EOF
chmod +x "$work/bin/cargo"

while IFS= read -r f; do
	for s in "" .sha256 .sig; do echo x >"$work/dist/$f$s"; done
done < <(
	v="$version"
	printf '%s\n' \
		"arcane-uplink_${v}_windows_x86_64-setup.exe" \
		"arcane-uplink_${v}_linux_amd64.deb" \
		"arcane-uplink_${v}_linux_x86_64.rpm" \
		"arcane-uplink_${v}_linux_x86_64.AppImage" \
		"arcane-uplink_${v}_linux_x86_64.flatpak"
)

run() { # extra env assignments as args; prints the exit code
	local rc=0
	env PATH="$work/bin:$PATH" RELEASE_VERSION="$version" RELEASE_PROJECT_URL="$gitlab" \
		CI_PROJECT_URL="$gitlab" "$@" bash "$here/scripts/ci/release-manifest.sh" "$work/dist" >/dev/null 2>&1 || rc=$?
	echo "$rc"
}

# The manifests list only ci_release_installers, so the Flatpak bundle must be
# signed without being one of them.
listed() { # ci_release_* function: how often it names the Flatpak bundle
	bash -c '. "$1/scripts/ci/lib.sh"; "$2" "$3"' _ "$here" "$1" "$version" | grep -c '\.flatpak$' || true
}
check "the Flatpak bundle is signed" 1 "$(listed ci_release_signed)"
check "the Flatpak bundle is not an updater installer" 0 "$(listed ci_release_installers)"

check "manifest script succeeds" 0 "$(run)"
check "gitlab manifest uses gitlab downloads" 1 "$(grep -c "\"url\": \"$gitlab/-/releases/v$version/downloads/f.deb\"" "$work/dist/latest.json")"
check "gitlab notes link the gitlab release" 1 "$(grep -c "see $gitlab/-/releases/v$version" "$work/dist/latest.json")"
check "github manifest uses github downloads" 1 "$(grep -c "\"url\": \"$github/releases/download/v$version/f.deb\"" "$work/dist/github/latest.json")"
check "github notes link the github release" 1 "$(grep -c "see $github/releases/tag/v$version" "$work/dist/github/latest.json")"

rm -rf "$work/dist/github"
check "GITHUB_RELEASE_URL overrides the repo" 0 "$(run GITHUB_RELEASE_URL=https://github.example.test/o/r)"
check "override reaches the manifest" 1 "$(grep -c 'https://github.example.test/o/r/releases/download/' "$work/dist/github/latest.json")"

check "a github manifest with foreign URLs fails" 1 "$(run FAKE_BAD_BASE="$github")"

[[ $failures -eq 0 ]] || exit 1
