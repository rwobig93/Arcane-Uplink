#!/usr/bin/env bash
# Run this directly on a real host or VM (Ubuntu 22.04/24.04, Fedora,
# Debian 12, Arch, ...) to fill in the rows of the distro/kernel matrix that
# could NOT be exercised from this spike's Windows+Docker Desktop dev
# environment (Docker containers all share the host's single WSL2 6.6
# kernel, regardless of the base image's userspace - see
# temp/research/spike-0-4-results.md "what was/wasn't tested").
#
# Usage (on the target host, as a user with sudo):
#   git clone <repo> && cd arcane-uplink/spikes/linux-ebpf-net
#   sudo ./scripts/matrix.sh [duration_secs]
#
# Prints a single results row in the same format as the results doc's
# table, plus raw log output above it. Requires: a Rust toolchain able to
# install nightly + rust-src (rustup), a C toolchain, and root (or
# CAP_BPF+CAP_PERFMON+CAP_NET_RAW+CAP_NET_ADMIN via `setcap`/systemd
# ambient capabilities - see the `--ambient-caps` note below) plus iperf3.
set -euo pipefail

DURATION="${1:-60}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

log() { echo "[matrix] $*" >&2; }

require() {
    command -v "$1" >/dev/null 2>&1 || {
        log "missing required command: $1"
        return 1
    }
}

detect_distro() {
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        echo "${PRETTY_NAME:-unknown}"
    else
        echo "unknown"
    fi
}

main() {
    local distro kernel btf_present="N" fentry_note="unknown" load_ok="N"

    distro="$(detect_distro)"
    kernel="$(uname -r)"
    log "distro: $distro"
    log "kernel: $kernel"

    if [ -r /sys/kernel/btf/vmlinux ]; then
        btf_present="Y"
    fi
    log "BTF present: $btf_present"

    require rustup || {
        log "install rustup first: https://rustup.rs"
        exit 1
    }
    require iperf3 || log "iperf3 not found - install it (apt/dnf/pacman install iperf3) for the load-test step"

    rustup toolchain install nightly --component rust-src >/dev/null

    if ! command -v bpf-linker >/dev/null 2>&1; then
        log "installing bpf-linker (prebuilt release binary)"
        curl -fsSL -o /tmp/bpf-linker.tar.zst \
            https://github.com/aya-rs/bpf-linker/releases/latest/download/bpf-linker-x86_64-unknown-linux-musl.tar.zst
        mkdir -p "$HOME/.local/bin"
        tar --zstd -xf /tmp/bpf-linker.tar.zst -C "$HOME/.local/bin"
        export PATH="$HOME/.local/bin:$PATH"
    fi

    log "building netspike-ebpf"
    (cd "$HERE/netspike-ebpf" && cargo +nightly build --release)

    log "building netspike"
    (cd "$HERE/netspike" && cargo build --release)

    load_ok="Y"

    log "starting netspike for ${DURATION}s (needs root or CAP_BPF+CAP_PERFMON+CAP_NET_RAW+CAP_NET_ADMIN)"
    log "generate traffic in another shell during this window, e.g.:"
    log "  iperf3 -s &  (once)"
    log "  iperf3 -c 127.0.0.1 -t ${DURATION}"
    "$HERE/netspike/target/release/netspike" --duration-secs "$DURATION" 2>&1 | tee "/tmp/netspike-matrix-$$.log" || load_ok="N"

    echo
    echo "=== matrix row (paste into temp/research/spike-0-4-results.md) ==="
    printf '| %s | %s | BTF=%s | fentry_note=%s | load_ok=%s |\n' \
        "$distro" "$kernel" "$btf_present" "$fentry_note" "$load_ok"
    echo "(fentry-vs-kprobe per hook: grep 'attached ' the log above for exact per-hook mode)"
}

main "$@"
