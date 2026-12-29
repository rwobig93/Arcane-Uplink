#!/usr/bin/env bash
# CI build:linux: deb, rpm, AppImage, Flatpak bundle and the standalone agent
# tarball, renamed into the release contract asset names (ci_release_installers,
# ci_release_flatpak and ci_release_tarball in scripts/ci/lib.sh) in a flat dist
# directory and checksummed. Always
# UNSIGNED: build jobs run repo code (build.rs) and never receive the signing
# key - the release pipeline's release:sign job signs
# (scripts/ci/release-sign.sh).
#
# Usage: scripts/ci/build-linux.sh <dist-dir>
# Env: RELEASE_VERSION / RELEASE_SKIP (release:version dotenv, main only).
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# shellcheck source=scripts/ci/lib.sh
. scripts/ci/lib.sh

dist="${1:?usage: build-linux.sh <dist-dir>}"

if ci_release_skipped; then
	exit 0
fi

version="$(ci_resolve_version)"
ci_log "building Linux artifacts for $version"

if [[ -n "${RELEASE_VERSION:-}" ]]; then
	cargo xtask version write "$version" || ci_die "cargo xtask version write $version failed"
fi

# Same inputs give the same binaries: build paths are remapped and embedded
# timestamps follow the commit (see docs/development/building.md).
SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
export SOURCE_DATE_EPOCH
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$repo_root=/src --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
bundle="target/release/bundle"
rm -rf "$bundle" "$dist" "$repo_root/debug-symbols"
mkdir -p "$dist"

# Builds uplink-ui + uplink-agent (https-checks) and packages them per the
# crates/uplink-app/Cargo.toml packager/generate-rpm metadata.
bash packaging/linux/build-packages.sh "$bundle" || ci_die "packaging/linux/build-packages.sh failed"

bash scripts/ci/check-release-binaries.sh target/release/uplink-ui target/release/uplink-agent || ci_die "release guard failed"

ci_collect_one "$dist/arcane-uplink_${version}_linux_amd64.deb" "$bundle/deb/*.deb" "$version"
ci_collect_one "$dist/arcane-uplink_${version}_linux_x86_64.rpm" "$bundle/rpm/*.rpm" "$version"
ci_collect_one "$dist/arcane-uplink_${version}_linux_x86_64.AppImage" "$bundle/appimage/*.AppImage" "$version"
ci_collect_one "$dist/$(ci_release_flatpak "$version")" "$bundle/flatpak/*.flatpak" "$version"

bash packaging/linux/tarball/build-agent-tarball.sh "$version" "$dist" || ci_die "agent tarball build failed"
ci_require_file "$dist/arcane-uplink-agent-${version}-linux-x86_64.tar.gz"

# Checksums here, before release:sign adds .sig files, so no .sig.sha256
# files appear.
cargo xtask checksums "$dist" || ci_die "cargo xtask checksums $dist failed"

installers=(
	"arcane-uplink_${version}_linux_amd64.deb"
	"arcane-uplink_${version}_linux_x86_64.rpm"
	"arcane-uplink_${version}_linux_x86_64.AppImage"
)
for file in "${installers[@]}" "arcane-uplink-agent-${version}-linux-x86_64.tar.gz" "$(ci_release_flatpak "$version")"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
done
ci_log "dist contents:"
ls -l "$dist" >&2
bash scripts/ci/check-artifact-sizes.sh "$dist" || ci_die "artifact size check failed"
