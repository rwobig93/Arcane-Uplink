#!/usr/bin/env bash
# CI build:linux (item 11-5): deb, rpm, AppImage and the standalone agent
# tarball, renamed into the contract asset names (temp/todo/11-9) in a flat
# dist directory and checksummed. Always UNSIGNED: build jobs run repo code
# (build.rs, npm lifecycle scripts) and never receive the signing key - the
# release pipeline's release:sign job signs (scripts/ci/release-sign.sh).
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

bundle="target/release/bundle"
rm -rf "$bundle" "$dist"
mkdir -p "$dist"

# Stages the release sidecar, builds the workspace (agent with https-checks)
# and the frontend; then Tauri bundles deb/rpm/AppImage per
# ui/src-tauri/tauri.linux.conf.json (which embeds target/release/uplink-agent).
cargo xtask build --release || ci_die "cargo xtask build --release failed"
pnpm --dir ui tauri build || ci_die "pnpm tauri build failed"

ci_collect_one "$dist/arcane-uplink_${version}_linux_amd64.deb" "$bundle/deb/*.deb" "$version"
ci_collect_one "$dist/arcane-uplink_${version}_linux_x86_64.rpm" "$bundle/rpm/*.rpm" "$version"
ci_collect_one "$dist/arcane-uplink_${version}_linux_x86_64.AppImage" "$bundle/appimage/*.AppImage" "$version"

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
for file in "${installers[@]}" "arcane-uplink-agent-${version}-linux-x86_64.tar.gz"; do
	ci_require_file "$dist/$file"
	ci_require_file "$dist/$file.sha256"
done
ci_log "dist contents:"
ls -l "$dist" >&2
