#!/usr/bin/env bash
# Writes the release notes for $RELEASE_VERSION to <out-file>: the section
# `cargo xtask version notes` renders with git-cliff (cliff.toml) from the
# Conventional Commits since the previous v* tag up to CI_COMMIT_SHA (else
# HEAD), followed by an "Install and verify" block. Used by release-publish.sh,
# and runnable on its own for a dry run. Needs git-cliff (in the CI image) and
# full history with tags (GIT_DEPTH: "0"; fetched here in CI).
#
# The heading carries the UTC publish date; nothing is written to the repo.
#
# Usage: scripts/ci/release-notes.sh <out-file> <dist-dir>
#        <dist-dir> holds rpm-gpg-fingerprint.txt from release-sign-rpm.sh.
# Env:   RELEASE_VERSION (X.Y.Z), RELEASE_PROJECT_URL (release page base),
#        CI_COMMIT_SHA (optional), RELEASE_NOTES_DATE (optional, YYYY-MM-DD).
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

out="${1:?usage: release-notes.sh <out-file> <dist-dir>}"
dist="${2:?usage: release-notes.sh <out-file> <dist-dir>}"
ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env RELEASE_PROJECT_URL
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
ci_require_release_history

release_url="$RELEASE_PROJECT_URL/-/releases/v$version"
downloads_url="$release_url/downloads"
date_utc="${RELEASE_NOTES_DATE:-$(date -u +%Y-%m-%d)}"

rpm_key_file="$(ci_rpm_public_key_file)"
rpm_fingerprint_path="$dist/$(ci_rpm_fingerprint_file)"
ci_require_file "$rpm_fingerprint_path"
rpm_fingerprint="$(tr -d '[:space:]' <"$rpm_fingerprint_path")"
[[ "$rpm_fingerprint" =~ ^([0-9A-F]{40}|[0-9A-F]{64})$ ]] ||
	ci_die "$rpm_fingerprint_path does not hold an uppercase 40 or 64 hex digit fingerprint"

# minisign public key line (the base64-wrapped .pub holds the comment, then the key).
updater_public_key() {
	base64 -d packaging/updater/updater.pub | awk 'NR == 2 { print; exit }'
}

# Fedora/RHEL guidance. Kept in one function so the verification wording can
# change independently of the rest of the notes.
rpm_install_block() {
	local rpm="arcane-uplink_${version}_linux_x86_64.rpm"
	printf '**Fedora / RHEL (rpm)**\n\n'
	printf 'The rpm is GPG-signed with the Arcane Uplink release key, fingerprint `%s`. Check the key, import it, then let rpm and dnf verify the package:\n\n' "$rpm_fingerprint"
	printf '```\ncurl -LO %s/%s\ngpg --show-keys %s\nsudo rpm --import %s\nrpm -K %s\nsudo dnf install --setopt=localpkg_gpgcheck=1 ./%s\n```\n\n' \
		"$downloads_url" "$rpm_key_file" "$rpm_key_file" "$rpm_key_file" "$rpm" "$rpm"
	printf '`gpg --show-keys` must print the fingerprint above and `rpm -K` must report `digests signatures OK`; stop if either differs. The key is imported once and covers later releases signed with it.\n\n'
}

install_block() {
	local installer="arcane-uplink_${version}_windows_x86_64-setup.exe"
	local deb="arcane-uplink_${version}_linux_amd64.deb"
	local appimage="arcane-uplink_${version}_linux_x86_64.AppImage"
	local public_key
	public_key="$(updater_public_key)"
	[[ -n "$public_key" ]] || ci_die "could not read the minisign public key from packaging/updater/updater.pub"

	printf '## Install and verify\n\n'
	printf '**Windows**\n\n'
	printf 'Run `%s`. The installer is not Authenticode-signed, so Windows SmartScreen may show "Windows protected your PC". Choose **More info**, then **Run anyway**. Check the download against its checksum and minisign signature first (see below).\n\n' "$installer"
	rpm_install_block
	printf '**Debian / Ubuntu**\n\n```\nsudo apt install ./%s\n```\n\n' "$deb"
	printf '**AppImage**\n\n```\nchmod +x %s\n./%s\n```\n\n' "$appimage" "$appimage"
	printf 'The AppImage runs the desktop app only; without an installed agent service it starts in degraded mode.\n\n'
	printf '**Verify a download**\n\n'
	printf 'Every installer and the agent tarball has a `.sha256` checksum and a minisign `.sig`. Assuming `<file>` is the installer you downloaded:\n\n'
	printf '```\nsha256sum -c <file>.sha256\nbase64 -d <file>.sig > <file>.minisig\nminisign -Vm <file> -x <file>.minisig -P %s\n```\n\n' "$public_key"
	printf 'The public key is also committed as `packaging/updater/updater.pub`.\n\n'
	printf 'Downloads: %s\n\n' "$downloads_url"
	printf 'User guide: %s/-/blob/v%s/docs/user/README.md\n' "$RELEASE_PROJECT_URL" "$version"
}

section="$(cargo xtask version notes --version "$version")" || ci_die "cargo xtask version notes failed for $version"

mkdir -p "$(dirname "$out")"
{
	printf '## Arcane Uplink v%s - %s\n\n' "$version" "$date_utc"
	if [[ -n "${CI_COMMIT_SHA:-}" ]]; then
		printf 'Commit: %s\n\n' "$CI_COMMIT_SHA"
	fi
	printf '%s\n\n' "$section"
	install_block
} >"$out"
