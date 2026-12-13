#!/usr/bin/env bash
# CI release:sbom: writes one CycloneDX 1.5 SBOM archive per OS into <dist-dir>:
#   arcane-uplink_<V>_windows_x86_64.sbom.tar.gz  (+ .sha256)
#   arcane-uplink_<V>_linux_x86_64.sbom.tar.gz    (+ .sha256)
# Each archive holds one JSON document per shipped binary package (uplink-app
# builds uplink-ui, uplink-agent builds uplink-agent), resolved for that OS's
# target triple from Cargo.lock. The eBPF object crate has its own lockfile and
# is not covered.
#
# Runs in a secret-free job: release:sign never sees these files, so they carry
# a checksum only (release-publish.sh verifies it before any upload).
#
# cargo-cyclonedx (Apache-2.0, https://github.com/CycloneDX/cyclonedx-rust-cargo)
# is downloaded as the upstream release archive and verified against the SHA-256
# pinned below; re-pin by changing the version and the checksum (the release
# publishes <archive>.sha256) together. CARGO_CYCLONEDX_BIN points at an
# already installed binary instead (local runs).
#
# Usage: scripts/ci/release-sbom.sh <dist-dir> [--dry-run]
#        --dry-run verifies the tool pin and the lockfile and prints the plan
#        without downloading or writing anything.
# Env:   RELEASE_VERSION (X.Y.Z, from the release:version dotenv),
#        CARGO_CYCLONEDX_BIN (optional).
# Exit:  0 on success or when release:version skipped the release; 1 otherwise.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

CYCLONEDX_VERSION="0.5.10"
CYCLONEDX_ARCHIVE="cargo-cyclonedx-x86_64-unknown-linux-gnu.tar.xz"
CYCLONEDX_SHA256="2e4ef64a53c0a38d4b7d805c593b5f47ecd29821e98d81e484d03abaa0edb95f"
CYCLONEDX_URL="https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-${CYCLONEDX_VERSION}/${CYCLONEDX_ARCHIVE}"

# os:target-triple
targets=("windows:x86_64-pc-windows-msvc" "linux:x86_64-unknown-linux-gnu")
# Packages whose binaries ship in the installers.
packages=("uplink-app" "uplink-agent")

dist="${1:?usage: release-sbom.sh <dist-dir> [--dry-run]}"
dry_run=0
[[ "${2:-}" != "--dry-run" ]] || dry_run=1

if ci_release_skipped; then
	exit 0
fi

ci_require_env RELEASE_VERSION "from the release:version dotenv"
version="$RELEASE_VERSION"
ci_is_semver "$version" || ci_die "RELEASE_VERSION '$version' is not X.Y.Z"
ci_require_file Cargo.lock
[[ "$CYCLONEDX_SHA256" =~ ^[0-9a-f]{64}$ ]] || ci_die "CYCLONEDX_SHA256 is not a lowercase SHA-256"

if [[ "$dry_run" -eq 1 ]]; then
	ci_log "dry run: cargo-cyclonedx $CYCLONEDX_VERSION from $CYCLONEDX_URL (sha256 $CYCLONEDX_SHA256)"
	for entry in "${targets[@]}"; do
		ci_log "dry run: ${entry%%:*} -> ${entry#*:}, packages: ${packages[*]}"
	done
	exit 0
fi

work="$(mktemp -d)"
marker="$work/marker"
cleanup() {
	# cargo-cyclonedx writes next to each Cargo.toml; leave no files in the tree.
	find crates xtask -maxdepth 2 -type f -name '*.json' -newer "$marker" -delete 2>/dev/null || true
	rm -rf "$work"
}
trap cleanup EXIT
: >"$marker"

# --- the tool --------------------------------------------------------------------
if [[ -n "${CARGO_CYCLONEDX_BIN:-}" ]]; then
	ci_require_file "$CARGO_CYCLONEDX_BIN"
	mkdir -p "$work/bin"
	cp -- "$CARGO_CYCLONEDX_BIN" "$work/bin/cargo-cyclonedx"
else
	for tool in curl tar xz; do
		command -v "$tool" >/dev/null 2>&1 || ci_die "$tool not found in this job image"
	done
	curl --fail --silent --show-error --location --output "$work/$CYCLONEDX_ARCHIVE" "$CYCLONEDX_URL" ||
		ci_die "download of $CYCLONEDX_URL failed"
	printf '%s  %s\n' "$CYCLONEDX_SHA256" "$work/$CYCLONEDX_ARCHIVE" | sha256sum --check --strict --quiet ||
		ci_die "$CYCLONEDX_ARCHIVE does not match the pinned SHA-256"
	mkdir -p "$work/unpacked" "$work/bin"
	tar -xJf "$work/$CYCLONEDX_ARCHIVE" -C "$work/unpacked"
	found="$(find "$work/unpacked" -type f -name cargo-cyclonedx | head -n 1)"
	[[ -n "$found" ]] || ci_die "cargo-cyclonedx binary not found in $CYCLONEDX_ARCHIVE"
	cp -- "$found" "$work/bin/cargo-cyclonedx"
fi
chmod +x "$work/bin/cargo-cyclonedx"
export PATH="$work/bin:$PATH"
ci_log "$(cargo cyclonedx --version)"

# --- one archive per OS ----------------------------------------------------------
mkdir -p "$dist"
for entry in "${targets[@]}"; do
	os="${entry%%:*}"
	triple="${entry#*:}"
	stage="$work/stage-$os"
	mkdir -p "$stage"
	for package in "${packages[@]}"; do
		: >"$marker"
		cargo cyclonedx --manifest-path "crates/$package/Cargo.toml" \
			--format json --spec-version 1.5 --target "$triple" >&2 ||
			ci_die "cargo cyclonedx failed for $package ($triple)"
		mapfile -t produced < <(find "crates/$package" -maxdepth 1 -type f -name '*.json' -newer "$marker")
		[[ ${#produced[@]} -eq 1 ]] || ci_die "expected one SBOM in crates/$package, found ${#produced[@]}: ${produced[*]:-none}"
		cp -- "${produced[0]}" "$stage/$package.cdx.json"
		ci_require_file "$stage/$package.cdx.json"
		grep -q '"bomFormat": *"CycloneDX"' "$stage/$package.cdx.json" || ci_die "$package SBOM is not a CycloneDX document"
		find crates xtask -maxdepth 2 -type f -name '*.json' -newer "$marker" -delete
	done
	archive="arcane-uplink_${version}_${os}_x86_64.sbom.tar.gz"
	# Fixed ordering, owner and mtime keep the archive byte-stable for equal input.
	tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf - -C "$stage" . | gzip -n >"$dist/$archive"
	(cd "$dist" && sha256sum "$archive" >"$archive.sha256")
	ci_log "wrote $dist/$archive"
done

git diff --quiet -- Cargo.lock || ci_die "Cargo.lock changed while generating the SBOMs - the build lockfile is not authoritative"
mapfile -t expected < <(ci_release_sboms "$version")
for file in "${expected[@]}"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
done
ci_log "SBOMs written for $version"
