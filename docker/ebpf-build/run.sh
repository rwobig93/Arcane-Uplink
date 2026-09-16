#!/usr/bin/env bash
# Host-side runner for the Linux network collector image (Linux, macOS or
# Git Bash on Windows with Docker Desktop). Builds the image, then runs
# docker/ebpf-build/test-network-linux.sh <mode> with the container flags
# that mode needs. Build output lives in the named volumes
# arcane-uplink-net-linux-target / arcane-uplink-net-linux-cargo-registry,
# never in the host tree.
#
#   docker/ebpf-build/run.sh build-ebpf        # object at /target/ebpf/... in the volume
#   docker/ebpf-build/run.sh fixtures
#   docker/ebpf-build/run.sh live-ebpf         # --privileged, host pid/cgroup namespaces
#   docker/ebpf-build/run.sh live-degraded     # unprivileged container
#
# Kernel caveat (spike 0-4): every container shares the Docker host kernel
# (WSL2 6.6 on Docker Desktop); other kernels need real hosts/VMs.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
image="arcane-uplink-net-linux:latest"
mode="${1:-fixtures}"

source_path="$repo"
if command -v cygpath >/dev/null 2>&1; then
    source_path="$(cygpath -w "$repo")"
fi

docker build -q -t "$image" "$here" >/dev/null

flags=()
case "$mode" in
    live-ebpf | live-ebpf-kprobe | capture-fixtures)
        flags=(--privileged --pid=host --cgroupns=host)
        ;;
esac

MSYS_NO_PATHCONV=1 docker run --rm "${flags[@]}" \
    --mount "type=bind,source=$source_path,target=/work" \
    -v arcane-uplink-net-linux-target:/target \
    -v arcane-uplink-net-linux-cargo-registry:/usr/local/cargo/registry \
    -w /work "$image" bash /work/docker/ebpf-build/test-network-linux.sh "$mode"
