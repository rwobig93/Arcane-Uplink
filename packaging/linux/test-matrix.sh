#!/usr/bin/env bash
# Install/start/upgrade/remove matrix for the arcane-uplink-agent packaging. Runs each distro in a
# privileged Docker container with systemd as PID 1 (required to actually
# exercise `systemctl start`/`enable` and get a real `active (running)`
# state, not just unpack the package) - see CONTRIBUTING.md "Scripts" for
# why this isn't wired through `cargo xtask` (it's Linux/Docker-only, unlike
# the cross-platform build/test/lint commands there).
#
# Arch and openSUSE Tumbleweed have no native deb/rpm target here (no
# pacman/zypper packages are built - see packaging/linux/README.md); for
# those two this instead exercises the distro-agnostic standalone tarball's
# install.sh/uninstall.sh.
#
# Prerequisites: deb/rpm packages already built under target/release/bundle
# (`packaging/linux/build-packages.sh`) and the standalone tarball built
# (`packaging/linux/tarball/build-agent-tarball.sh`).
#
# ubuntu22 has an older glibc than the deb declares: apt must refuse it there.
#
# Usage: packaging/linux/test-matrix.sh [--bundle-dir DIR] [distro ...]
#   --bundle-dir DIR takes a repo-relative directory holding prebuilt deb/
#   and rpm/ sets (default target/release/bundle), e.g. a set built by
#   cross-version-upgrade.sh build.
#   No distro arguments runs the full matrix. Distro names: debian13
#   ubuntu22 ubuntu24 fedora arch opensuse. `systemd-analyze security` is
#   additionally recorded for ubuntu24 (the representative distro for
#   that criterion).
#
# Uses Docker volume/container names prefixed "arcane-uplink-matrix-test-" so
# concurrent work on other items never collides.
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
cd "$SCRIPT_DIR/../.."

ARCANE_REPO_ROOT="$(arcane_repo_root)"
REPO_ROOT="$ARCANE_REPO_ROOT"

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

# `start_systemd_container` and the unit-state assertions live in
# lib/docker-systemd.sh, shared with scriptlet-upgrade-test.sh.
start_systemd_container() { docker_systemd_start "$@"; }

# PID-1 bootstraps. The debian:*, ubuntu:* and opensuse/tumbleweed base
# images ship NO systemd at all (no /sbin/init), so systemd has to be
# installed before it can be exec'd as PID 1 - there is no fixing that from
# a `docker exec` afterwards, PID 1 is already something else by then.
# archlinux:latest and fedora are the exceptions (fedora still needs the
# package, arch already symlinks /sbin/init -> systemd).
APT_BOOTSTRAP='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus >/dev/null'
DNF_BOOTSTRAP='dnf install -y -q systemd >/dev/null 2>&1'
ZYPPER_BOOTSTRAP='zypper --non-interactive --quiet install systemd >/dev/null'

UNIT="arcane-uplink-agent.service"

# assert_unit <container> <expected-state> <what>
assert_unit() { docker_systemd_assert_state "$1" "$UNIT" "$2" "$3"; }

POLKIT_POLICY=/usr/share/polkit-1/actions/dev.arcaneuplink.policy
POLKIT_RULES=/usr/share/polkit-1/rules.d/50-arcane-uplink.rules
POLKIT_PKLA=/var/lib/polkit-1/localauthority/10-vendor.d/dev.arcaneuplink.pkla

# assert_polkit_files <container> present|absent
# Present also checks the lines the arcane-uplink group grant depends on: the
# group rule (polkit 0.106+), the .pkla entry (polkit 0.105) and the agent
# account as owner of all four actions.
assert_polkit_files() {
    local name="$1" want="$2" f line
    for f in "$POLKIT_POLICY" "$POLKIT_RULES" "$POLKIT_PKLA"; do
        if [[ "$want" == present ]]; then
            docker exec "$name" test -f "$f" || { echo "  FAIL - $f missing" >&2; return 1; }
        elif docker exec "$name" test -e "$f"; then
            echo "  FAIL - $f left after remove" >&2
            return 1
        fi
    done
    if [[ "$want" == present ]]; then
        docker exec "$name" grep -qF 'subject.isInGroup("arcane-uplink")' "$POLKIT_RULES" \
            || { echo "  FAIL - $POLKIT_RULES has no arcane-uplink group rule" >&2; return 1; }
        for line in Identity=unix-group:arcane-uplink Action=dev.arcaneuplink.configure-egress \
            ResultAny=yes ResultInactive=yes ResultActive=yes; do
            docker exec "$name" grep -qxF "$line" "$POLKIT_PKLA" \
                || { echo "  FAIL - $POLKIT_PKLA lacks '$line'" >&2; return 1; }
        done
        test "$(docker exec "$name" grep -cF '"org.freedesktop.policykit.owner">unix-user:arcane-uplink<' "$POLKIT_POLICY")" = 4 \
            || { echo "  FAIL - $POLKIT_POLICY does not name the agent account as owner of all four actions" >&2; return 1; }
    fi
    echo "  ok   - polkit policy, rules and .pkla $want"
}

test_deb_distro() {
    local label="$1" image="$2"
    local name="arcane-uplink-matrix-test-${label}"
    require_artifact "$BUNDLE_DIR/deb/*.deb" ".deb package"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): fresh install ==="
    start_systemd_container "$name" "$image" "$APT_BOOTSTRAP"
    docker exec "$name" bash -lc "apt-get update -y && apt-get install -y /workspace/$BUNDLE_DIR/deb/*.deb"
    # A fresh install enables and starts the unit (agent/scripts/common.sh).
    assert_unit "$name" active "fresh install starts the service"
    assert_polkit_files "$name" present

    # --- regression: upgrade with the service RUNNING ---
    echo "=== $label: upgrade while running (reinstall over itself, surrogate for a version bump) ==="
    # No manual `systemctl start` anywhere below. prerm must leave the unit
    # alone on `upgrade` and postinst's try-restart must bring it back onto
    # the new files by itself; if either half regresses this assertion fails.
    docker exec "$name" bash -lc "apt-get install -y --reinstall /workspace/$BUNDLE_DIR/deb/*.deb"
    assert_unit "$name" active "upgrade with service running leaves it running"

    # --- guard: upgrade with the service DELIBERATELY STOPPED ---
    echo "=== $label: upgrade while stopped ==="
    docker exec "$name" systemctl stop "$UNIT"
    assert_unit "$name" inactive "precondition: admin stopped the service"
    docker exec "$name" bash -lc "apt-get install -y --reinstall /workspace/$BUNDLE_DIR/deb/*.deb"
    assert_unit "$name" inactive "upgrade must not start a deliberately stopped service"

    if [[ "$label" == "ubuntu24" ]]; then
        echo "=== $label: systemd-analyze security ==="
        docker exec "$name" systemd-analyze security "$UNIT" || true
    fi

    echo "=== $label: remove ==="
    # Start it again first: prerm still has to stop the unit on a real
    # `remove` (only the `upgrade` path stopped stopping it), and purging an
    # already-stopped unit would not prove that.
    docker exec "$name" systemctl start "$UNIT"
    assert_unit "$name" active "precondition: running before purge"
    docker exec "$name" bash -lc "apt-get purge -y arcane-uplink"
    if docker exec "$name" systemctl is-active "$UNIT" >/dev/null 2>&1; then
        echo "$label: still active after purge" >&2
        return 1
    fi
    echo "  ok   - purge stops the service"
    assert_polkit_files "$name" absent
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

test_deb_refused() {
    local label="$1" image="$2" output
    local name="arcane-uplink-matrix-test-${label}"
    require_artifact "$BUNDLE_DIR/deb/*.deb" ".deb package"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): the deb is refused ==="
    if output="$(docker run --rm --name "$name" -v "$ARCANE_REPO_ROOT:/workspace:ro" "$image" bash -c \
        "apt-get update -qq >/dev/null && apt-get install -y /workspace/$BUNDLE_DIR/deb/*.deb" 2>&1)"; then
        echo "  FAIL - apt installed the deb" >&2
        return 1
    fi
    if ! grep -qF 'Depends: libc6 (>=' <<<"$output"; then
        printf '%s\n' "$output" >&2
        echo "  FAIL - apt failed for another reason than the glibc requirement" >&2
        return 1
    fi
    echo "  ok   - apt refuses the deb over its libc6 requirement"
    echo "=== $label: PASS ==="
}

test_rpm_distro() {
    local label="$1" image="$2"
    local name="arcane-uplink-matrix-test-${label}"
    require_artifact "$BUNDLE_DIR/rpm/*.rpm" ".rpm package"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): fresh install ==="
    start_systemd_container "$name" "$image" "$DNF_BOOTSTRAP"
    docker exec "$name" bash -lc "dnf install -y /workspace/$BUNDLE_DIR/rpm/*.rpm"
    assert_unit "$name" active "fresh install starts the service"
    assert_polkit_files "$name" present

    # --- regression: upgrade with the service RUNNING ---
    echo "=== $label: upgrade while running (reinstall over itself, surrogate for a version bump) ==="
    # No manual `systemctl start` anywhere below. The restart has to come
    # from the OLD package's %postun (rpm runs it last on an upgrade:
    # new %pre -> files -> new %post -> old %preun -> old %postun), with
    # %preun leaving a running unit alone.
    docker exec "$name" bash -lc "dnf reinstall -y /workspace/$BUNDLE_DIR/rpm/*.rpm"
    assert_unit "$name" active "upgrade with service running leaves it running"
    # %postun's `rm -rf /var/lib/arcane-uplink` is guarded by `$1 = 0`; if a
    # reinstall/upgrade ever passed 0 it would silently eat the agent's
    # database, so assert the guard held.
    docker exec "$name" test -d /var/lib/arcane-uplink \
        || { echo "  FAIL - upgrade deleted /var/lib/arcane-uplink" >&2; return 1; }
    echo "  ok   - upgrade keeps /var/lib/arcane-uplink"

    # --- guard: upgrade with the service DELIBERATELY STOPPED ---
    echo "=== $label: upgrade while stopped ==="
    docker exec "$name" systemctl stop "$UNIT"
    assert_unit "$name" inactive "precondition: admin stopped the service"
    docker exec "$name" bash -lc "dnf reinstall -y /workspace/$BUNDLE_DIR/rpm/*.rpm"
    assert_unit "$name" inactive "upgrade must not start a deliberately stopped service"

    echo "=== $label: remove ==="
    # Start it again first - %preun still has to stop the unit when $1 = 0.
    docker exec "$name" systemctl start "$UNIT"
    assert_unit "$name" active "precondition: running before remove"
    docker exec "$name" bash -lc "dnf remove -y arcane-uplink"
    if docker exec "$name" systemctl is-active "$UNIT" >/dev/null 2>&1; then
        echo "$label: still active after remove" >&2
        return 1
    fi
    echo "  ok   - remove stops the service"
    assert_polkit_files "$name" absent
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

test_tarball_distro() {
    local label="$1" image="$2" bootstrap="$3"
    local name="arcane-uplink-matrix-test-${label}"
    require_artifact "$TARBALL_DIR/*.tar.gz" "standalone agent tarball"
    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $label ($image): tarball install ==="
    # The bootstrap must run as PID 1 before /sbin/init, not after: on
    # opensuse/tumbleweed there is no systemd in the image to be PID 1 yet.
    start_systemd_container "$name" "$image" "$bootstrap"
    docker exec "$name" bash -lc "mkdir -p /tmp/pkg && tar xzf /workspace/$TARBALL_DIR/*.tar.gz -C /tmp/pkg --strip-components=1 && cd /tmp/pkg && ./install.sh"
    docker exec "$name" systemctl start "$UNIT"
    assert_unit "$name" active "tarball install then manual start"
    assert_polkit_files "$name" present
    echo "=== $label: remove ==="
    docker exec "$name" bash -lc "cd /tmp/pkg && ./uninstall.sh --purge"
    if docker exec "$name" systemctl is-active "$UNIT" >/dev/null 2>&1; then
        echo "$label: still active after uninstall" >&2
        return 1
    fi
    assert_polkit_files "$name" absent
    docker rm -f "$name" >/dev/null
    echo "=== $label: PASS ==="
}

run_one() {
    case "$1" in
        debian13) test_deb_distro debian13 debian:13 ;;
        ubuntu22) test_deb_refused ubuntu22 ubuntu:22.04 ;;
        ubuntu24) test_deb_distro ubuntu24 ubuntu:24.04 ;;
        fedora) test_rpm_distro fedora fedora:latest ;;
        arch) test_tarball_distro arch archlinux:latest "pacman -Sy --noconfirm --needed systemd >/dev/null" ;;
        opensuse) test_tarball_distro opensuse opensuse/tumbleweed "$ZYPPER_BOOTSTRAP" ;;
        *)
            echo "unknown distro '$1' (expected one of: debian13 ubuntu22 ubuntu24 fedora arch opensuse)" >&2
            exit 1
            ;;
    esac
}

if [[ "${1:-}" == "--bundle-dir" ]]; then
    [[ -n "${2:-}" ]] || { echo "test-matrix.sh: --bundle-dir needs a directory" >&2; exit 1; }
    BUNDLE_DIR="${2%/}"
    shift 2
fi

distros=("$@")
if [[ ${#distros[@]} -eq 0 ]]; then
    distros=(debian13 ubuntu22 ubuntu24 fedora arch opensuse)
fi

for d in "${distros[@]}"; do
    run_one "$d"
done

echo "All requested distros passed."
