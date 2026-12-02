#!/usr/bin/env bash
# CI release:sign (items 11-6/11-7, review fix): the ONLY job that receives
# TAURI_SIGNING_PRIVATE_KEY / _PASSWORD (historical names; they hold a
# base64-wrapped, password-encrypted minisign key; environment scope
# release-signing, see packaging/updater/README.md). No Node and no Tauri CLI:
# signing and verification run through `cargo xtask` (or `$XTASK_BIN`, a
# prebuilt xtask). It
#   1. checks the unsigned build output (every contract file, .sha256 matches,
#      no .sig yet),
#   2. signs every installer (`xtask sign-artifacts`),
#   3. verifies every .sig against the public key (default
#      packaging/updater/updater.pub, override with UPDATER_PUBLIC_KEY for
#      dry runs with a throwaway key) - a wrong key in the CI variables fails
#      here instead of shipping unverifiable updates.
# Checksums are made by the build jobs, before signing (no .sig.sha256).
#
# Usage: scripts/ci/release-sign.sh <dist-dir>
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: release-sign.sh <dist-dir>}"

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
ci_require_env TAURI_SIGNING_PRIVATE_KEY "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
ci_require_env TAURI_SIGNING_PRIVATE_KEY_PASSWORD "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
for tool in sha256sum; do
	command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this job image"
done

public_key="${UPDATER_PUBLIC_KEY:-packaging/updater/updater.pub}"
ci_require_file "$public_key"

# --- 1. unsigned build output ------------------------------------------------
mapfile -t installers < <(ci_release_installers "$version")
tarball="arcane-uplink-agent-${version}-linux-x86_64.tar.gz"
for file in "${installers[@]}" "$tarball"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
	(cd "$dist" && sha256sum --check --strict --quiet "$file.sha256") ||
		ci_die "$dist/$file does not match $file.sha256 - artifact changed after the build job"
done
for file in "${installers[@]}"; do
	[[ ! -e "$dist/$file.sig" ]] || ci_die "$dist/$file.sig came from a build job - builds must stay unsigned; only release:sign signs"
done

# --- 2. sign ---------------------------------------------------------------------
# In-process minisign signer (xtask); the key is read from the environment and
# never printed. The TAURI_SIGNING_* names are historical.
ci_log "signing ${#installers[@]} installer(s)"
ci_xtask sign-artifacts "$dist" </dev/null >&2 || ci_die "xtask sign-artifacts failed"
for file in "${installers[@]}"; do
	ci_require_file "$dist/$file.sig"
done

# --- 3. verify against the embedded public key -----------------------------------
for file in "${installers[@]}"; do
	ci_xtask verify-signature "$dist/$file" --public-key "$public_key" >&2 ||
		ci_die "$file.sig does not verify against $public_key - wrong key in TAURI_SIGNING_PRIVATE_KEY?"
	ci_log "verified $file.sig"
done

ci_log "signed ${#installers[@]} installer(s) for $version"
ls -l "$dist" >&2
