#!/usr/bin/env bash
# Writes the release notes for $RELEASE_VERSION to <out-file>: the section
# `cargo xtask version notes` renders with git-cliff (cliff.toml) from the
# Conventional Commits since the previous v* tag up to CI_COMMIT_SHA (else
# HEAD), followed by "Install" and "Verify" blocks. Used by release-publish.sh,
# and runnable on its own for a dry run. Needs git-cliff (in the CI image) and
# full history with tags (GIT_DEPTH: "0"; fetched here in CI). There is no title,
# date or commit line: the release page shows them. Nothing is written to the repo.
#
# Usage: scripts/ci/release-notes.sh <out-file> <dist-dir>
#        <dist-dir> holds rpm-gpg-fingerprint.txt from release-sign-rpm.sh.
# Env:   RELEASE_VERSION (X.Y.Z), RELEASE_PROJECT_URL (release page base),
#        CI_COMMIT_SHA (optional).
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
	printf '### Fedora / RHEL\n\n'
	printf 'The rpm is GPG-signed with the Arcane Uplink release key, fingerprint `%s`. Check the key, import it, then let rpm and dnf verify the package:\n\n' "$rpm_fingerprint"
	printf '```sh\ncurl -LO %s/%s\ngpg --show-keys %s\nsudo rpm --import %s\nrpm -K %s\nsudo dnf install --setopt=localpkg_gpgcheck=1 ./%s\n```\n\n' \
		"$downloads_url" "$rpm_key_file" "$rpm_key_file" "$rpm_key_file" "$rpm" "$rpm"
	printf '`gpg --show-keys` must print the fingerprint above and `rpm -K` must report `digests signatures OK`; stop if either differs. The key is imported once and covers later releases signed with it\n\n'
}

flatpak_install_block() {
	local bundle
	bundle="$(ci_release_flatpak "$version")"
	printf '### Flatpak\n\n```sh\nflatpak install ./%s\n```\n\n' "$bundle"
	printf 'The Flatpak runs the desktop app only and needs the agent service of this release or newer, from the deb, rpm or agent tarball. Flatpak downloads its runtime from Flathub. It does not update itself: install the bundle of each new release the same way\n\n'
}

install_block() {
	local installer="arcane-uplink_${version}_windows_x86_64-setup.exe"
	local deb="arcane-uplink_${version}_linux_amd64.deb"
	local appimage="arcane-uplink_${version}_linux_x86_64.AppImage"

	printf '## Install\n\n'
	printf '### Windows\n\n'
	printf 'Run `%s`. The installer is not Authenticode-signed, so Windows SmartScreen may show "Windows protected your PC". Choose **More info**, then **Run anyway**. Check the download against its checksum and minisign signature first (see Verify below)\n\n' "$installer"
	printf '### Debian / Ubuntu\n\n```sh\nsudo apt install ./%s\n```\n\n' "$deb"
	rpm_install_block
	printf '### AppImage\n\n```sh\nchmod +x %s\n./%s\n```\n\n' "$appimage" "$appimage"
	printf 'The AppImage runs the desktop app only; without an installed agent service it starts in degraded mode\n\n'
	flatpak_install_block
}

verify_block() {
	local public_key file
	public_key="$(updater_public_key)"
	[[ -n "$public_key" ]] || ci_die "could not read the minisign public key from packaging/updater/updater.pub"

	printf '## Verify\n\n'
	printf 'Every installer, the Flatpak bundle, the agent tarball and the SBOM archives have a `.sha256` checksum and a minisign `.sig`. With `<file>` standing for the file you downloaded:\n\n'
	printf '```sh\nsha256sum -c <file>.sha256\nbase64 -d <file>.sig > <file>.minisig\nminisign -Vm <file> -x <file>.minisig -P %s\n```\n\n' "$public_key"
	printf 'The public key is also committed as `packaging/updater/updater.pub`\n\n'
	printf 'Other files attached to this release:\n\n'
	while IFS= read -r file; do
		printf -- '- `%s`: CycloneDX JSON lists of the components in each shipped binary\n' "$file"
	done < <(ci_release_sboms "$version")
	while IFS= read -r file; do
		printf -- '- `%s`: source code of a bundled GPL-2.0 PawnIO component\n' "$file"
	done < <(ci_release_sources)
	printf '\nDownloads: %s\n\n' "$downloads_url"
	printf 'User guide: %s/-/blob/v%s/docs/user/README.md\n' "$RELEASE_PROJECT_URL" "$version"
}

section="$(cargo xtask version notes --version "$version")" || ci_die "cargo xtask version notes failed for $version"

mkdir -p "$(dirname "$out")"
{
	printf '%s\n\n' "$section"
	install_block
	verify_block
} >"$out"
