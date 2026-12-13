#!/usr/bin/env bash
# CI release:sign: the ONLY job that receives UPDATER_SIGNING_KEY /
# UPDATER_SIGNING_KEY_PASSWORD (a base64-wrapped, password-encrypted minisign
# key; environment scope release-signing, see packaging/updater/README.md).
# The legacy names TAURI_SIGNING_PRIVATE_KEY / TAURI_SIGNING_PRIVATE_KEY_PASSWORD
# are accepted until the old variables are deleted; xtask still reads them, so
# the values are exported under those names for it.
#
# No Node and no Tauri CLI: signing and verification run through `cargo xtask`,
# or in CI through `$XTASK_BIN`, the xtask binary build:xtask compiled from a
# fresh clone in a digest-pinned upstream rust image without caches. It
#   1. verifies $XTASK_BIN against XTASK_SHA256 (build:xtask's dotenv) before
#      running it,
#   2. checks the unsigned build output (every contract file, .sha256 matches,
#      no .sig yet),
#   3. signs every installer and the agent tarball (`xtask sign-artifacts`),
#   4. verifies every .sig against the public key (default
#      packaging/updater/updater.pub, override with UPDATER_PUBLIC_KEY for
#      dry runs with a throwaway key) - a wrong key in the CI variables fails
#      here instead of shipping unverifiable updates.
# Checksums are made by the build jobs, before signing (no .sig.sha256); the
# rpm's is remade by release-sign-rpm.sh, which GPG-signs the rpm in the same
# job before this script runs.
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
# Legacy fallback: remove with the old variables after one green release.
if [[ -z "${UPDATER_SIGNING_KEY:-}" && -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]]; then
	ci_log "UPDATER_SIGNING_KEY is not set - using the legacy TAURI_SIGNING_PRIVATE_KEY"
	UPDATER_SIGNING_KEY="$TAURI_SIGNING_PRIVATE_KEY"
fi
if [[ -z "${UPDATER_SIGNING_KEY_PASSWORD:-}" && -n "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}" ]]; then
	UPDATER_SIGNING_KEY_PASSWORD="$TAURI_SIGNING_PRIVATE_KEY_PASSWORD"
fi
ci_require_env UPDATER_SIGNING_KEY "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
ci_require_env UPDATER_SIGNING_KEY_PASSWORD "Protected + masked variable with environment scope release-signing - see packaging/updater/README.md"
export TAURI_SIGNING_PRIVATE_KEY="$UPDATER_SIGNING_KEY" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$UPDATER_SIGNING_KEY_PASSWORD"
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
for tool in sha256sum; do
	command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this job image"
done

public_key="${UPDATER_PUBLIC_KEY:-packaging/updater/updater.pub}"
ci_require_file "$public_key"

# --- 1. the signer binary ------------------------------------------------------
# In CI the key must only ever reach the binary build:xtask produced; a local
# dry run (no CI) may fall back to `cargo xtask`.
if [[ -n "${XTASK_BIN:-}" ]]; then
	ci_require_env XTASK_SHA256 "from the build:xtask dotenv"
	[[ "$XTASK_SHA256" =~ ^[0-9a-f]{64}$ ]] || ci_die "XTASK_SHA256 '$XTASK_SHA256' is not a lowercase SHA-256"
	ci_require_file "$XTASK_BIN"
	printf '%s  %s\n' "$XTASK_SHA256" "$XTASK_BIN" | sha256sum --check --strict --quiet ||
		ci_die "$XTASK_BIN does not match XTASK_SHA256 from build:xtask - refusing to run it with the signing key"
	chmod +x "$XTASK_BIN"
	ci_log "verified $XTASK_BIN (sha256 $XTASK_SHA256)"
elif [[ -n "${CI:-}" ]]; then
	ci_die "XTASK_BIN is not set - in CI the signing key only reaches the xtask binary built by build:xtask"
fi

# --- 2. unsigned build output --------------------------------------------------
mapfile -t signed < <(ci_release_signed "$version")
for file in "${signed[@]}"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
	(cd "$dist" && sha256sum --check --strict --quiet "$file.sha256") ||
		ci_die "$dist/$file does not match $file.sha256 - artifact changed after the build job"
	[[ ! -e "$dist/$file.sig" ]] || ci_die "$dist/$file.sig came from a build job - builds must stay unsigned; only release:sign signs"
done

# --- 3. sign ---------------------------------------------------------------------
# In-process minisign signer (xtask); the key is read from the environment and
# never printed. xtask reads the key under the legacy TAURI_SIGNING_* names.
ci_log "signing ${#signed[@]} artifact(s)"
ci_xtask sign-artifacts "$dist" </dev/null >&2 || ci_die "xtask sign-artifacts failed"
for file in "${signed[@]}"; do
	ci_require_file "$dist/$file.sig"
done

# --- 4. verify against the embedded public key -----------------------------------
for file in "${signed[@]}"; do
	ci_xtask verify-signature "$dist/$file" --public-key "$public_key" >&2 ||
		ci_die "$file.sig does not verify against $public_key - wrong key in UPDATER_SIGNING_KEY?"
	ci_log "verified $file.sig"
done

ci_log "signed ${#signed[@]} artifact(s) for $version"
ls -l "$dist" >&2
