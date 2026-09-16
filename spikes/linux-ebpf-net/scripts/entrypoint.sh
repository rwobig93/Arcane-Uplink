#!/usr/bin/env bash
# Container entrypoint for the spike 0-4 image. Kept as a single dispatcher
# script (rather than several Dockerfile CMD variants) so both `docker run`
# ad-hoc commands and scripts/*.sh wrappers share one implementation - see
# CONTRIBUTING.md "Scripts" for the same principle applied to the main repo
# via `cargo xtask`.
set -euo pipefail

cmd="${1:-build-and-run}"
shift || true

# tracefs isn't auto-mounted inside a plain container even with
# --privileged (verified: /sys/kernel/tracing exists but is empty until
# mounted) - mount it best-effort; commands that don't need it (e.g.
# build-ebpf) still work fine if this fails for lack of privilege.
mount -t tracefs tracefs /sys/kernel/tracing >/dev/null 2>&1 || true

build_ebpf() {
    echo "== building netspike-ebpf (bpfel-unknown-none, release) =="
    (cd /workspace/netspike-ebpf && cargo +nightly build --release)
}

build_userspace() {
    echo "== building netspike (userspace loader, release) =="
    (cd /workspace/netspike && cargo build --release)
}

case "$cmd" in
    build-ebpf)
        build_ebpf
        ;;
    build-userspace)
        build_userspace
        ;;
    build)
        build_ebpf
        build_userspace
        ;;
    test-cgroup)
        # cgroup fixture unit tests only need the userspace crate's host
        # target build, not the eBPF object.
        (cd /workspace/netspike && cargo test --release cgroup::)
        ;;
    dump-tracepoint-format)
        cat /sys/kernel/tracing/events/sock/inet_sock_set_state/format 2>/dev/null \
            || cat /sys/kernel/debug/tracing/events/sock/inet_sock_set_state/format
        ;;
    check-btf)
        ls -la /sys/kernel/btf/vmlinux 2>&1 || echo "NO BTF FOUND"
        ;;
    proc-self-cgroup)
        cat /proc/self/cgroup
        echo "---"
        ls -la /sys/fs/cgroup/ 2>&1 | head -50
        ;;
    build-and-run)
        build_ebpf
        build_userspace
        exec /workspace/netspike/target/release/netspike "$@"
        ;;
    shell)
        exec bash
        ;;
    *)
        echo "unknown entrypoint command: $cmd" >&2
        echo "known commands: build-ebpf build-userspace build test-cgroup dump-tracepoint-format check-btf proc-self-cgroup build-and-run shell" >&2
        exit 1
        ;;
esac
