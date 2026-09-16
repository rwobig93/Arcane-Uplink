#!/usr/bin/env bash
# Install/start/upgrade/remove matrix for the arcane-uplink-agent packaging
# (packaging: item 4-2, plan step 9/success criteria). Runs each distro in a
# privileged Docker container with systemd as PID 1 (required to actually
# exercise `systemctl start`/`enable` and get a real `active (running)`
# state, not just unpack the package) - see CONTRIBUTING.md "Scripts" for
# why this isn't wired through `cargo xtask` (it's Linux/Docker-only, unlike
# the cross-platform build/test/lint commands there).
#
# Arch and openSUSE Tumbleweed have no native deb/rpm target here (Tauri
# does not produce pacman/zypper packages - see packaging/linux/README.md);
# for those two this instead exercises the distro-agnostic standalone
# tarball's install.sh/uninstall.sh.
#
# Prerequisites: deb/rpm bundles already built under target/release/bundle
# (`pnpm --dir ui tauri build` after `cargo xtask build`) and the standalone
# tarball built (`packaging/linux/tarball/build-agent-tarball.sh`).
#
# Usage: packaging/linux/test-matrix.sh [distro ...]
#   No arguments runs the full matrix. Distro names: debian12 debian13
#   ubuntu22 ubuntu24 fedora arch opensuse. `systemd-analyze security` is
#   additionally recorded for ubuntu24 (the plan's representative distro for
#   that success criterion).
#
# Uses Docker volume/container names prefixed "arcane-uplink-4-2-test-" so
# concurrent work on other items never collides.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

if [[ "${OSTYPE:-}" == "msys" || "${OSTYPE:-}" == "cygwin" ]]; then
    REPO_ROOT="$(pwd -W)"
else
    REPO_ROOT="$(pwd)"
fi
export MSYS_NO_PATHCONV=1

BUNDLE_DIR="target/release/bundle"
TARBALL_DIR="target/release/bundle/tarball"

require_artifact() {
    local glob="$1" what="$2"
    # shellcheck disable=SC2086
    if ! compgen -G "$glob" >/dev/null; then
        echo "test-matrix.sh: no $what found matching '$glob' - build it first" >&2
        exit 1
    fi
}

# Starts a detached, privileged "fake machine" container running systemd as
# PID 1, waits for it to reach basic.target, and returns its container name
# via stdout. Caller is responsible for `docker rm -f` when done.
start_systemd_container() {
    local name="$1" image="$2"
    docker run -d --privileged --name "$name" \
        --tmpfs /tmp --tmpfs /run --tmpfs /run/lock \
        -v "${REPO_ROOT}:/workspace:ro" \
        -v "/sys/fs/cgroup:/sys/fs/cgroup:rw" \
        --cgroupns=host \
        "$image" /sbin/init >/dev/null
    for _ in $(seq 1 30); do
        if docker exec "$name" systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'; then
            return 0
        fi
        sleep 1
    done
    echo "test-matrix.sh: $name did not reach a running systemd state in time" >&2
    docker logs "$name" >&2 || true
    return 1
}

assert_service_active() {
    local name="$1"
    docker exec "$name" systemctl is-active arcane-uplink-agent.service
}

test_deb_distro() {
    local label="$1" image="$2"
    local name="arcane-uplink-4-2-test-${label}"
    require_artifact "$BUNDLE_DIR/deb/*.deb" ".deb package"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): install ==="
    start_systemd_container "$name" "$image"
    docker exec "$name" bash -lc "apt-get update -y && apt-get install -y /workspace/$BUNDLE_DIR/deb/*.deb"
    docker exec "$name" systemctl start arcane-uplink-agent.service
    [[ "$(assert_service_active "$name")" == "active" ]] || { echo "$label: not active after install" >&2; return 1; }
    echo "=== $label: upgrade (reinstall over itself, surrogate for a version bump) ==="
    docker exec "$name" bash -lc "apt-get install -y --reinstall /workspace/$BUNDLE_DIR/deb/*.deb"
    docker exec "$name" systemctl start arcane-uplink-agent.service
    [[ "$(assert_service_active "$name")" == "active" ]] || { echo "$label: not active after upgrade" >&2; return 1; }
    if [[ "$label" == "ubuntu24" ]]; then
        echo "=== $label: systemd-analyze security ==="
        docker exec "$name" systemd-analyze security arcane-uplink-agent.service || true
    fi
    echo "=== $label: remove ==="
    docker exec "$name" bash -lc "apt-get purge -y arcane-uplink"
    if docker exec "$name" systemctl is-active arcane-uplink-agent.service >/dev/null 2>&1; then
        echo "$label: still active after purge" >&2
        return 1
    fi
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

test_rpm_distro() {
    local label="$1" image="$2"
    local name="arcane-uplink-4-2-test-${label}"
    require_artifact "$BUNDLE_DIR/rpm/*.rpm" ".rpm package"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): install ==="
    start_systemd_container "$name" "$image"
    docker exec "$name" bash -lc "dnf install -y /workspace/$BUNDLE_DIR/rpm/*.rpm"
    docker exec "$name" systemctl start arcane-uplink-agent.service
    [[ "$(assert_service_active "$name")" == "active" ]] || { echo "$label: not active after install" >&2; return 1; }
    echo "=== $label: upgrade (reinstall over itself, surrogate for a version bump) ==="
    docker exec "$name" bash -lc "dnf reinstall -y /workspace/$BUNDLE_DIR/rpm/*.rpm"
    docker exec "$name" systemctl start arcane-uplink-agent.service
    [[ "$(assert_service_active "$name")" == "active" ]] || { echo "$label: not active after upgrade" >&2; return 1; }
    echo "=== $label: remove ==="
    docker exec "$name" bash -lc "dnf remove -y arcane-uplink"
    if docker exec "$name" systemctl is-active arcane-uplink-agent.service >/dev/null 2>&1; then
        echo "$label: still active after remove" >&2
        return 1
    fi
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

test_tarball_distro() {
    local label="$1" image="$2" bootstrap="$3"
    local name="arcane-uplink-4-2-test-${label}"
    require_artifact "$TARBALL_DIR/*.tar.gz" "standalone agent tarball"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): tarball install ==="
    start_systemd_container "$name" "$image"
    docker exec "$name" bash -lc "$bootstrap"
    docker exec "$name" bash -lc "mkdir -p /tmp/pkg && tar xzf /workspace/$TARBALL_DIR/*.tar.gz -C /tmp/pkg --strip-components=1 && cd /tmp/pkg && ./install.sh"
    docker exec "$name" systemctl start arcane-uplink-agent.service
    [[ "$(assert_service_active "$name")" == "active" ]] || { echo "$label: not active after install" >&2; return 1; }
    echo "=== $label: remove ==="
    docker exec "$name" bash -lc "cd /tmp/pkg && ./uninstall.sh --purge"
    if docker exec "$name" systemctl is-active arcane-uplink-agent.service >/dev/null 2>&1; then
        echo "$label: still active after uninstall" >&2
        return 1
    fi
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

run_one() {
    case "$1" in
        debian12) test_deb_distro debian12 debian:12 ;;
        debian13) test_deb_distro debian13 debian:13 ;;
        ubuntu22) test_deb_distro ubuntu22 ubuntu:22.04 ;;
        ubuntu24) test_deb_distro ubuntu24 ubuntu:24.04 ;;
        fedora) test_rpm_distro fedora fedora:latest ;;
        arch) test_tarball_distro arch archlinux:latest "pacman -Sy --noconfirm systemd" ;;
        opensuse) test_tarball_distro opensuse opensuse/tumbleweed "zypper --non-interactive install systemd" ;;
        *)
            echo "unknown distro '$1' (expected one of: debian12 debian13 ubuntu22 ubuntu24 fedora arch opensuse)" >&2
            exit 1
            ;;
    esac
}

distros=("$@")
if [[ ${#distros[@]} -eq 0 ]]; then
    distros=(debian12 debian13 ubuntu22 ubuntu24 fedora arch opensuse)
fi

for d in "${distros[@]}"; do
    run_one "$d"
done

echo "All requested distros passed."
