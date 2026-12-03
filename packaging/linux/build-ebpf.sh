#!/usr/bin/env bash
# Builds the eBPF object of the network collector (crates/uplink-ebpf) and
# stages it at packaging/linux/agent/generated/uplink-ebpf.bpf.o, the path the
# deb/rpm packager tables and the agent tarball install from. The agent loads it
# from /usr/lib/arcane-uplink/uplink-ebpf.bpf.o; without it the Network page
# falls back to the sock_diag/procfs sources.
#
# The crate is not a workspace member: it builds with nightly
# `-Z build-std=core` on bpfel-unknown-none (its own rust-toolchain.toml) and
# needs bpf-linker. The docker/ui-build image carries both.
#
# Usage: packaging/linux/build-ebpf.sh
# Env:
#   UPLINK_EBPF_OBJECT  use this prebuilt ELF object instead of building
#                       (e.g. the output of `cargo xtask build-ebpf`)
# Exit: 0 when the staged object exists and is an ELF file, 1 otherwise.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

readonly STAGED="packaging/linux/agent/generated/uplink-ebpf.bpf.o"
readonly BUILT="target/ebpf/bpfel-unknown-none/release/uplink-ebpf"

die() {
	printf 'build-ebpf.sh: %s\n' "$*" >&2
	exit 1
}

if [[ -n "${UPLINK_EBPF_OBJECT:-}" ]]; then
	[[ -f "$UPLINK_EBPF_OBJECT" ]] || die "UPLINK_EBPF_OBJECT=$UPLINK_EBPF_OBJECT does not exist"
	source_object="$UPLINK_EBPF_OBJECT"
else
	command -v bpf-linker >/dev/null || die "bpf-linker not found (use the docker/ui-build image)"
	printf '== building crates/uplink-ebpf (release)\n' >&2
	(cd crates/uplink-ebpf && CARGO_TARGET_DIR="$repo_root/target/ebpf" cargo build --release --locked) ||
		die "cargo build of crates/uplink-ebpf failed"
	source_object="$BUILT"
fi

[[ -f "$source_object" ]] || die "eBPF object not found at $source_object"
[[ "$(head -c 4 "$source_object" | od -An -c | tr -d ' ')" == '177ELF' ]] ||
	die "$source_object is not an ELF object"

mkdir -p "$(dirname "$STAGED")"
install -m 0644 "$source_object" "$STAGED"
printf '== staged %s\n' "$STAGED" >&2
