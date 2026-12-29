#!/usr/bin/env bash
# Builds the Linux packages of the desktop app and agent from the metadata in
# crates/uplink-app/Cargo.toml:
#   deb, AppImage - cargo-packager ([package.metadata.packager] + .deb/.appimage)
#   rpm           - cargo-generate-rpm ([package.metadata.generate-rpm])
#   Flatpak       - flatpak/build-bundle.sh (desktop app only)
# cargo-packager cannot attach Debian maintainer scripts, so this script adds
# packaging/linux/agent/debian/{postinst,prerm,postrm} to the built deb with
# dpkg-deb. Always build through this script: a bare `cargo packager` deb
# never creates the service account or enables the unit.
#
# Output layout (consumed by test-matrix.sh and scripts/ci/build-linux.sh):
#   <out-dir>/deb/*.deb, <out-dir>/rpm/*.rpm,
#   <out-dir>/appimage/*.AppImage, <out-dir>/flatpak/*.flatpak
#
# Prerequisites: cargo-packager 0.11.8, cargo-generate-rpm 0.21.1, dpkg-deb,
# flatpak, appstreamcli (validates the AppStream metainfo), and for the eBPF object
# nightly + rust-src + bpf-linker (or UPLINK_EBPF_OBJECT=<prebuilt object>).
# Usage: packaging/linux/build-packages.sh [--skip-build] [out-dir]
#   --skip-build  package the binaries already in the cargo release dir and
#                 the eBPF object already staged by build-ebpf.sh
#   out-dir       defaults to target/release/bundle
set -euo pipefail

readonly PACKAGER_VERSION="0.11.8"
readonly GENERATE_RPM_VERSION="0.21.1"
readonly DEBIAN_SCRIPTS=(postinst prerm postrm)
# Staged by packaging/linux/build-ebpf.sh; the packager tables install it to
# /usr/lib/arcane-uplink/uplink-ebpf.bpf.o, where the agent loads it from.
readonly EBPF_OBJECT="packaging/linux/agent/generated/uplink-ebpf.bpf.o"

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
# Where split_debug_symbols leaves the <name>.debug files (kept out of the CI artifacts, which have a size limit).
DEBUG_SYMBOLS_DIR="${DEBUG_SYMBOLS_DIR:-$repo_root/debug-symbols}"

die() {
	printf 'build-packages.sh: %s\n' "$*" >&2
	exit 1
}

log() {
	printf '== %s\n' "$*" >&2
}

skip_build=0
if [[ "${1:-}" == "--skip-build" ]]; then
	skip_build=1
	shift
fi
out_dir="${1:-target/release/bundle}"
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

workspace_version() {
	local version
	version="$(sed -n '/^\[workspace\.package\]/,/^\[/{s/^version *= *"\([^"]*\)".*/\1/p}' Cargo.toml | head -n1)"
	[[ -n "$version" ]] || die "cannot read the workspace version from Cargo.toml"
	printf '%s\n' "$version"
}

require_tool_version() {
	local name="$1" expected="$2" actual
	actual="$("$name" --version 2>/dev/null | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -n1)" ||
		die "$name not found"
	[[ "$actual" == "$expected" ]] || die "$name $expected required, found ${actual:-none}"
}

# Adds what cargo-packager cannot write. A missing script must fail the build
# rather than ship a deb that never provisions or enables the service.
complete_deb() {
	local deb="$1" work script
	work="$(mktemp -d)"
	dpkg-deb --raw-extract "$deb" "$work/pkg"
	for script in "${DEBIAN_SCRIPTS[@]}"; do
		[[ -f "packaging/linux/agent/debian/$script" ]] || die "missing debian/$script"
		install -m 0755 "packaging/linux/agent/debian/$script" "$work/pkg/DEBIAN/$script"
	done
	sed -i '/^Depends: /a Recommends: smartmontools' "$work/pkg/DEBIAN/control"
	grep -qx 'Recommends: smartmontools' "$work/pkg/DEBIAN/control" || die "the deb has no Depends line to add the recommendation after"
	dpkg-deb --root-owner-group --build "$work/pkg" "$deb" >/dev/null
	rm -rf "$work"
}

assert_no_windows_resources() {
	local what="$1" listing="$2"
	if grep -qE '\.ps1$|(^|[[:space:]/])usr/lib/uplink-ui/' <<<"$listing"; then
		die "$what carries the Windows installer resources (resources in crates/uplink-app/Cargo.toml)"
	fi
}

# A package without the object silently degrades the Network page to the
# sock_diag/procfs sources, so a listing that lacks it fails the build.
assert_ebpf_object() {
	local what="$1" listing="$2"
	# `dpkg-deb --contents` prints `usr/lib/...` without a leading slash and
	# `rpm -qlp` prints `/usr/lib/...`, so accept both.
	grep -qE '(^|[[:space:]/])usr/lib/arcane-uplink/uplink-ebpf\.bpf\.o$' <<<"$listing" ||
		die "$what does not install /usr/lib/arcane-uplink/uplink-ebpf.bpf.o (packager tables in crates/uplink-app/Cargo.toml)"
}

# The rpm gets its glibc requirement from cargo-generate-rpm; the deb's is
# written by hand, so it is compared with what the binaries really need.
assert_glibc_floor() {
	local manifest="crates/uplink-app/Cargo.toml" release_dir="${CARGO_TARGET_DIR:-target}/release"
	local declared name needed
	declared="$(sed -n 's/^ *"libc6 (>= \([0-9.]*\))",.*/\1/p' "$manifest")"
	[[ -n "$declared" ]] || die "no \"libc6 (>= x.y)\" entry in the deb depends of $manifest"
	command -v objdump >/dev/null || die "objdump not found (install binutils)"
	for name in uplink-ui uplink-agent; do
		needed="$(objdump -T "$release_dir/$name" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' |
			cut -d_ -f2 | sort -uV | tail -n1)" || die "cannot read the glibc symbol versions of $release_dir/$name"
		[[ "$(printf '%s\n' "$needed" "$declared" | sort -V | tail -n1)" == "$declared" ]] ||
			die "$name needs GLIBC_$needed, but $manifest declares libc6 (>= $declared): raise it there and in the docs, or build on an older system"
	done
}

# Renders the metainfo template (release version from the workspace manifest,
# date from SOURCE_DATE_EPOCH when set) into the generated/ path the packager
# tables in crates/uplink-app/Cargo.toml install from, then validates it.
render_metainfo() {
	local src="packaging/linux/app/dev.arcaneuplink.app.metainfo.xml"
	local dest_dir="packaging/linux/app/generated"
	local version date
	version="$(workspace_version)"
	date="$(date -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}" +%F)"
	mkdir -p "$dest_dir"
	sed -e "s/@VERSION@/$version/" -e "s/@DATE@/$date/" "$src" >"$dest_dir/dev.arcaneuplink.app.metainfo.xml"
	appstreamcli validate --no-net "$dest_dir/dev.arcaneuplink.app.metainfo.xml" >&2 ||
		die "AppStream metainfo failed validation"
}

# Moves the debug info of each release binary into $DEBUG_SYMBOLS_DIR/<name>.debug
# (published as a CI artifact, never packaged) and strips the binary in place,
# keeping a debuglink so gdb finds the file next to a core dump.
split_debug_symbols() {
	local name bin release_dir="${CARGO_TARGET_DIR:-target}/release"
	command -v objcopy >/dev/null || die "objcopy not found (install binutils)"
	mkdir -p "$DEBUG_SYMBOLS_DIR"
	for name in uplink-ui uplink-agent; do
		bin="$release_dir/$name"
		[[ -f "$bin" ]] || die "$bin missing after the release build"
		objcopy --only-keep-debug "$bin" "$DEBUG_SYMBOLS_DIR/$name.debug"
		strip --strip-all "$bin"
		bin="$(realpath "$bin")"
		(cd "$DEBUG_SYMBOLS_DIR" && objcopy --add-gnu-debuglink="$name.debug" "$bin")
	done
}

require_tool_version cargo-packager "$PACKAGER_VERSION"
require_tool_version cargo-generate-rpm "$GENERATE_RPM_VERSION"
command -v dpkg-deb >/dev/null || die "dpkg-deb not found"
command -v appstreamcli >/dev/null || die "appstreamcli not found (install the appstream package)"
command -v flatpak >/dev/null ||
	die "flatpak not found (install the flatpak package; in CI the ui-build image must be republished, see docs/development/building.md)"

if [[ $skip_build -eq 0 ]]; then
	log "building uplink-ui and uplink-agent (release, https-checks)"
	# Line tables survive the build so the symbols can be split off below; the
	# shipped binaries are stripped again before any package is assembled.
	CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
		cargo build --release --locked -p uplink-app -p uplink-agent --features uplink-agent/https-checks
	split_debug_symbols
fi

log "glibc requirement"
assert_glibc_floor

log "AppStream metainfo"
render_metainfo

log "eBPF object"
if [[ $skip_build -eq 0 ]]; then
	bash packaging/linux/build-ebpf.sh || die "building the eBPF object failed"
fi
[[ -f "$EBPF_OBJECT" ]] || die "$EBPF_OBJECT missing - run packaging/linux/build-ebpf.sh first"

rm -rf "$out_dir/deb" "$out_dir/rpm" "$out_dir/appimage" "$out_dir/flatpak" "$out_dir/packager"
mkdir -p "$out_dir/deb" "$out_dir/rpm" "$out_dir/appimage"

# cargo-packager globs **/packager.{toml,json} under the working directory
# before reading Cargo.toml metadata; the app crate keeps that search small.
# linuxdeploy runs its AppImage plugin as an AppImage too; without FUSE (CI
# containers) that only works when every AppImage extracts itself first.
log "cargo packager (deb, appimage)"
(
	export APPIMAGE_EXTRACT_AND_RUN=1
	cd crates/uplink-app
	cargo packager --release --formats deb,appimage --packages uplink-app --out-dir "$out_dir/packager"
)

shopt -s nullglob
debs=("$out_dir"/packager/*.deb)
appimages=("$out_dir"/packager/*.AppImage)
shopt -u nullglob
[[ ${#debs[@]} -eq 1 ]] || die "expected one deb from cargo-packager, found ${#debs[@]}"
[[ ${#appimages[@]} -eq 1 ]] || die "expected one AppImage from cargo-packager, found ${#appimages[@]}"

assert_no_windows_resources "deb" "$(dpkg-deb --contents "${debs[0]}")"
assert_no_windows_resources "AppImage" \
	"$(cd "$out_dir/packager/.cargo-packager/appimage_deb/data" && find . -printf '/%P\n')"

assert_ebpf_object "deb" "$(dpkg-deb --contents "${debs[0]}")"

complete_deb "${debs[0]}"
mv "${debs[0]}" "$out_dir/deb/"
mv "${appimages[0]}" "$out_dir/appimage/"
rm -rf "$out_dir/packager"

log "cargo generate-rpm"
cargo generate-rpm -p crates/uplink-app -o "$out_dir/rpm/"
if command -v rpm >/dev/null; then
	for rpm_file in "$out_dir"/rpm/*.rpm; do
		assert_ebpf_object "rpm" "$(rpm -qlp "$rpm_file")"
	done
fi

log "Flatpak bundle"
bash packaging/linux/flatpak/build-bundle.sh "${CARGO_TARGET_DIR:-target}/release/uplink-ui" \
	packaging/linux/app/generated/dev.arcaneuplink.app.metainfo.xml \
	"$out_dir/flatpak/arcane-uplink_$(workspace_version)_linux_x86_64.flatpak" ||
	die "building the Flatpak bundle failed"

log "packages:"
ls -l "$out_dir"/deb "$out_dir"/rpm "$out_dir"/appimage "$out_dir"/flatpak >&2
