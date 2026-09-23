#!/usr/bin/env bash
# Shared bash library for the GitLab CI `general` (Linux) jobs. Source it:
#   . scripts/ci/lib.sh
# Every helper fails loudly (non-zero exit with a message on stderr); nothing
# here falls back silently.

ci_log() {
	printf '== %s\n' "$*" >&2
}

ci_die() {
	printf 'ERROR: %s\n' "$*" >&2
	exit 1
}

ci_require_file() {
	[[ -f "$1" && -s "$1" ]] || ci_die "expected file missing or empty: $1"
}

ci_require_env() {
	local name="$1"
	[[ -n "${!name:-}" ]] || ci_die "required CI variable $name is not set${2:+ - $2}"
}

ci_is_semver() {
	[[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
}

# True (exit 0) when release:version decided there is nothing to release.
# Logs the reason so a skipped job is never mistaken for a silent pass.
ci_release_skipped() {
	if [[ "${RELEASE_SKIP:-}" == "1" ]]; then
		ci_log "RELEASE_SKIP=1 - no release-worthy commits since the latest v* tag; nothing to do"
		return 0
	fi
	return 1
}

# The release version for a main pipeline (dotenv RELEASE_VERSION, required)
# or, outside the release pipeline (manual MR builds), the declared one.
ci_resolve_version() {
	local version
	if [[ -n "${RELEASE_VERSION:-}" ]]; then
		version="$RELEASE_VERSION"
	elif [[ "${CI_PIPELINE_SOURCE:-}" == "parent_pipeline" ]]; then
		ci_die "RELEASE_VERSION missing in the release pipeline - release:version dotenv not received"
	else
		version="$(cargo xtask version current)" || ci_die "cargo xtask version current failed"
	fi
	ci_is_semver "$version" || ci_die "not an X.Y.Z version: '$version'"
	printf '%s\n' "$version"
}

# Contract (temp/todo/11-9): installer asset names for version $1.
ci_release_installers() {
	local v="$1"
	printf '%s\n' \
		"arcane-uplink_${v}_windows_x86_64-setup.exe" \
		"arcane-uplink_${v}_linux_amd64.deb" \
		"arcane-uplink_${v}_linux_x86_64.rpm" \
		"arcane-uplink_${v}_linux_x86_64.AppImage"
}

# Every file a release publishes for version $1: installers (+ .sha256, .sig),
# the agent tarball (+ .sha256) and latest.json.
ci_release_files() {
	local v="$1" installer
	while IFS= read -r installer; do
		printf '%s\n' "$installer" "$installer.sha256" "$installer.sig"
	done < <(ci_release_installers "$v")
	printf '%s\n' \
		"arcane-uplink-agent-${v}-linux-x86_64.tar.gz" \
		"arcane-uplink-agent-${v}-linux-x86_64.tar.gz.sha256" \
		"latest.json"
}

# Moves exactly one file matching glob $2 (must contain version $3) to $1.
ci_collect_one() {
	local dest="$1" pattern="$2" version="$3"
	local matches=()
	shopt -s nullglob
	# shellcheck disable=SC2206
	matches=($pattern)
	shopt -u nullglob
	[[ ${#matches[@]} -eq 1 ]] || ci_die "expected exactly one bundle matching '$pattern', found ${#matches[@]}: ${matches[*]:-none}"
	[[ "$(basename "${matches[0]}")" == *"$version"* ]] || ci_die "bundle '${matches[0]}' does not carry version $version (version write missing?)"
	cp -- "${matches[0]}" "$dest"
	ci_log "collected ${matches[0]} -> $dest"
}

# Tripwire for every job except release:sign: the updater signing key must be
# scoped to the release-signing environment (packaging/updater/README.md), so
# it is never visible here. Fails without printing the value.
ci_assert_no_signing_key() {
	local name
	for name in TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD; do
		[[ -z "${!name:-}" ]] ||
			ci_die "$name is visible to this job - set its GitLab environment scope to release-signing (packaging/updater/README.md \"One-time GitLab setup\"); only release:sign may receive it"
	done
}

# before_script for every Linux job in the ui-build image. Runs in the job's
# own shell, so it deliberately does not change shell options.
ci_linux_setup() {
	mkdir -p "$CI_PROJECT_DIR/.pnpm-store"
	pnpm config set store-dir "$CI_PROJECT_DIR/.pnpm-store" >/dev/null
	ci_log "rustc: $(rustc --version) | node: $(node --version) | pnpm: $(pnpm --version) | cargo-deny: $(cargo deny --version 2>/dev/null || echo missing)"
	local node_major
	node_major="$(node --version | sed -E 's/^v([0-9]+).*/\1/')"
	[[ "$node_major" == "${NODE_MAJOR:-24}" ]] || ci_die "node major $node_major, expected ${NODE_MAJOR:-24} - rebuild the ui-build image"
}
