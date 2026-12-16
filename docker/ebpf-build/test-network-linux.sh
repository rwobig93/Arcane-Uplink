#!/usr/bin/env bash
# Linux network collector build/test entry, run INSIDE the
# arcane-uplink-net-linux image with the repository mounted at /work.
# Host side: docker/ebpf-build/run.sh <mode> picks the container flags.
#
# Modes:
#   build-ebpf        build crates/uplink-ebpf -> $OBJ (nightly + bpf-linker)
#   fixtures          kernel-independent tests (fixtures + module unit tests)
#   capture-fixtures  regenerate tests/fixtures/network/linux/captured/*
#   embed-check       cargo check with the object embedded (--cfg uplink_ebpf_embed)
#   live-ebpf         privileged live tests (needs --privileged --pid=host --cgroupns=host)
#   live-degraded     unprivileged live tests, test binary run as uid 1000 without caps
#   all-unprivileged  fixtures + embed-check + live-degraded
set -euo pipefail
cd /work

export CARGO_TARGET_DIR=/target/collectors
export CARGO_INCREMENTAL=0
OBJ=/target/ebpf/bpfel-unknown-none/release/uplink-ebpf
mode="${1:-fixtures}"

build_ebpf() {
    (cd crates/uplink-ebpf && CARGO_TARGET_DIR=/target/ebpf cargo build --release)
    ls -l "$OBJ"
}

test_binary() {
    cargo test -p uplink-collectors --test "$1" --no-run 2>&1 \
        | sed -n "s|.*Executable tests/$1.rs (\(.*\))|\1|p" | tail -n 1
}

fixtures() {
    cargo test -p uplink-collectors --test network_linux_fixtures
    cargo test -p uplink-collectors --lib network::linux
}

embed_check() {
    build_ebpf
    CARGO_TARGET_DIR=/target/embed UPLINK_EBPF_OBJECT="$OBJ" RUSTFLAGS="--cfg uplink_ebpf_embed" \
        cargo check -p uplink-collectors
}

live_degraded() {
    bin="$(test_binary network_linux_live)"
    [ -n "$bin" ] || { echo "live test binary not found" >&2; exit 1; }
    chmod -R o+rx /target/collectors/debug/deps
    setpriv --reuid=1000 --regid=1000 --clear-groups --inh-caps=-all --bounding-set=-all \
        env HOME=/home/uplink UPLINK_NET_LINUX_LIVE=degraded "$bin" --test-threads=1 --nocapture
}

case "$mode" in
    build-ebpf) build_ebpf ;;
    fixtures) fixtures ;;
    capture-fixtures)
        UPLINK_CAPTURE_FIXTURES=1 cargo test -p uplink-collectors --test network_linux_fixtures \
            capture_live_fixtures -- --ignored --nocapture
        ;;
    embed-check) embed_check ;;
    live-ebpf)
        build_ebpf
        UPLINK_NET_LINUX_LIVE=ebpf UPLINK_EBPF_OBJECT="$OBJ" \
            cargo test -p uplink-collectors --test network_linux_live -- --test-threads=1 --nocapture
        ;;
    live-ebpf-kprobe)
        build_ebpf
        UPLINK_NET_LINUX_LIVE=ebpf UPLINK_EBPF_OBJECT="$OBJ" UPLINK_EBPF_FORCE_KPROBE=1 \
            cargo test -p uplink-collectors --test network_linux_live ebpf_attributes_iperf3 -- --nocapture
        ;;
    live-degraded) live_degraded ;;
    all-unprivileged)
        fixtures
        embed_check
        live_degraded
        ;;
    *)
        echo "unknown mode: $mode" >&2
        exit 2
        ;;
esac
