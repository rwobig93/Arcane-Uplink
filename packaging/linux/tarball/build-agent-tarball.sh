#!/usr/bin/env bash
# Assembles the standalone arcane-uplink-agent tarball for AppImage users. Run after the workspace has been built
# in release mode (`packaging/linux/build-packages.sh` / `cargo build --release -p
# uplink-agent`) - this script only stages and archives already-built
# artifacts, it does not build anything itself. The eBPF object must already
# be staged by packaging/linux/build-ebpf.sh (build-packages.sh does that).
#
# Usage: packaging/linux/tarball/build-agent-tarball.sh [version] [output-dir]
#   version     defaults to the uplink-agent crate version from Cargo.toml
#   output-dir  defaults to target/release/bundle/tarball
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$repo_root"

binary="target/release/uplink-agent"
if [[ ! -f "$binary" ]]; then
    echo "build-agent-tarball.sh: $binary not found - build it first (cargo build --release -p uplink-agent)" >&2
    exit 1
fi

version="${1:-}"
if [[ -z "$version" ]]; then
    version="$(cargo metadata --no-deps --format-version 1 |
        python3 -c 'import json,sys; d=json.load(sys.stdin); print(next(p["version"] for p in d["packages"] if p["name"] == "uplink-agent"))' 2>/dev/null ||
        grep -m1 '^version' crates/uplink-agent/Cargo.toml | sed -E 's/version *= *"(.*)"/\1/')"
fi

output_dir="${2:-target/release/bundle/tarball}"
mkdir -p "$output_dir"

stage_name="arcane-uplink-agent-${version}-linux-x86_64"
stage_dir="$(mktemp -d)/$stage_name"
mkdir -p "$stage_dir/sysusers.d" "$stage_dir/tmpfiles.d"

install -m755 "$binary" "$stage_dir/uplink-agent"
install -m644 crates/uplink-agent/dist/linux/arcane-uplink-agent.service \
    "$stage_dir/arcane-uplink-agent.service"
install -m644 crates/uplink-agent/dist/linux/arcane-uplink-act.socket \
    "$stage_dir/arcane-uplink-act.socket"
install -m644 "crates/uplink-agent/dist/linux/arcane-uplink-act@.service" \
    "$stage_dir/arcane-uplink-act@.service"
install -m644 crates/uplink-agent/dist/linux/arcane-uplink-smart.socket \
    "$stage_dir/arcane-uplink-smart.socket"
install -m644 "crates/uplink-agent/dist/linux/arcane-uplink-smart@.service" \
    "$stage_dir/arcane-uplink-smart@.service"
install -m644 crates/uplink-agent/dist/linux/arcane-uplink-disk-setup.service \
    "$stage_dir/arcane-uplink-disk-setup.service"
install -m644 crates/uplink-agent/dist/linux/dev.arcaneuplink.policy \
    "$stage_dir/dev.arcaneuplink.policy"
install -m644 crates/uplink-agent/dist/linux/50-arcane-uplink.rules \
    "$stage_dir/50-arcane-uplink.rules"
install -m644 crates/uplink-agent/dist/linux/dev.arcaneuplink.pkla \
    "$stage_dir/dev.arcaneuplink.pkla"
install -m644 packaging/linux/agent/sysusers.d/arcane-uplink.conf \
    "$stage_dir/sysusers.d/arcane-uplink.conf"
install -m644 packaging/linux/agent/tmpfiles.d/arcane-uplink.conf \
    "$stage_dir/tmpfiles.d/arcane-uplink.conf"
install -m644 packaging/linux/agent/tmpfiles.d/arcane-uplink-sudoers.conf \
    "$stage_dir/tmpfiles.d/arcane-uplink-sudoers.conf"
ebpf_object="packaging/linux/agent/generated/uplink-ebpf.bpf.o"
if [[ ! -f "$ebpf_object" ]]; then
    echo "build-agent-tarball.sh: $ebpf_object not found - run packaging/linux/build-ebpf.sh first" >&2
    exit 1
fi
install -m644 "$ebpf_object" "$stage_dir/uplink-ebpf.bpf.o"
install -m755 packaging/linux/tarball/install.sh "$stage_dir/install.sh"
install -m755 packaging/linux/tarball/uninstall.sh "$stage_dir/uninstall.sh"

tar -C "$(dirname "$stage_dir")" -czf "$output_dir/$stage_name.tar.gz" "$stage_name"
rm -rf "$(dirname "$stage_dir")"

echo "Wrote $output_dir/$stage_name.tar.gz"
