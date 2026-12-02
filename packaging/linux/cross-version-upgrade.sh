#!/usr/bin/env bash
# Proves the deb/rpm upgrade restart contract with REAL packages of two
# versions and the real agent binary under its shipped Type=notify unit
# (scriptlet-upgrade-test.sh proves the scriptlets only, with stubs).
#
#   build   builds package set A (the current tree, version N) and set B
#           (the same tree stamped N+0.0.1) into temp/cross-upgrade/pkgs/{A,B}
#           inside the ui-build image. Works on a throwaway copy of the
#           tree (committed HEAD; ARCANE_SOURCE=worktree for uncommitted
#           changes) under temp/cross-upgrade/src, so the repo's own
#           version files and target dir are never touched.
#   test    for Debian (deb) and Fedora (rpm) in privileged systemd
#           containers:
#             - A installs enabled but not started; starting it reaches
#               `active` (Type=notify, so only after the agent sent READY=1)
#             - upgrading to B while running restarts the unit onto the new
#               binary: new MainPID, /proc/<pid>/exe is B's agent, package
#               version is B, enabled state and the data dir are preserved
#             - an admin-disabled unit stays disabled and stopped across the
#               upgrade
#   all     build, then test (default)
#
# The agent has no --version flag, so "runs the new binary" is proven by
# comparing the sha256 of /proc/<MainPID>/exe with the installed file and
# with the sha256 of A's binary (which must differ), plus the package
# manager's version.
#
# Prerequisites: docker (privileged), tar. Test mode needs the package sets
# under the repo (they are mounted at /workspace).
# Usage: packaging/linux/cross-version-upgrade.sh [build|test|all] [deb|rpm|both]
#   ARCANE_PKGS_A / ARCANE_PKGS_B  repo-relative dirs holding deb/ and rpm/
#                                  (default temp/cross-upgrade/pkgs/{A,B})
#   ARCANE_SOURCE                  head (default) or worktree, build mode only
#   ARCANE_DEB_IMAGE / ARCANE_RPM_IMAGE  default debian:13 / fedora:latest
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
cd "$SCRIPT_DIR/../.."

ARCANE_REPO_ROOT="$(arcane_repo_root)"
UNIT="arcane-uplink-agent.service"
WORK_DIR="temp/cross-upgrade"
PKGS_A="${ARCANE_PKGS_A:-$WORK_DIR/pkgs/A}"
PKGS_B="${ARCANE_PKGS_B:-$WORK_DIR/pkgs/B}"
DEB_IMAGE="${ARCANE_DEB_IMAGE:-debian:13}"
RPM_IMAGE="${ARCANE_RPM_IMAGE:-fedora:latest}"
UI_IMAGE="arcane-uplink-app-linux:latest"
DEB_BOOTSTRAP='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus >/dev/null'
RPM_BOOTSTRAP='dnf install -y -q systemd >/dev/null'
DATA_MARKER=/var/lib/arcane-uplink/cross-upgrade-marker

die() { echo "cross-version-upgrade.sh: $*" >&2; exit 1; }
ok() { echo "  ok   - $*"; }
check() { # check <description> <command...>
    local what="$1"
    shift
    if "$@"; then ok "$what"; else echo "  FAIL - $what" >&2; return 1; fi
}
host_path() {
    if [[ "${OSTYPE:-}" == "msys" || "${OSTYPE:-}" == "cygwin" ]]; then cygpath -w "$(cd "$1" && pwd)"; else realpath "$1"; fi
}
cexec() { docker exec "$1" bash -euo pipefail -c "$2"; }

# ------------------------------------------------------------------ build --
# Runs inside the ui-build image: build A, stamp the tree with the next patch
# version through the repo's own `xtask version write`, build B.
BUILD_SCRIPT='
set -euo pipefail
export CARGO_INCREMENTAL=0
cur="$(sed -n "s/^version = \"\(.*\)\"/\1/p" Cargo.toml | head -n1)"
next="${cur%.*}.$(( ${cur##*.} + 1 ))"
echo "== building A ($cur)"
packaging/linux/build-packages.sh /out/A
echo "== stamping $next"
cargo run -q --locked -p xtask -- version write "$next"
echo "== building B ($next)"
packaging/linux/build-packages.sh /out/B
'

build_packages() {
    local src="$WORK_DIR/src" out="$WORK_DIR/pkgs"
    command -v git >/dev/null || die "git not found"
    echo "=== staging ${ARCANE_SOURCE:-head} in $src ==="
    rm -rf "$src" "$out"
    mkdir -p "$src" "$out"
    if [[ "${ARCANE_SOURCE:-head}" == worktree ]]; then
        git ls-files -z --cached --others --exclude-standard \
            | tar --null --ignore-failed-read -T - -cf - 2>/dev/null \
            | tar -xf - -C "$src"
    else
        git archive HEAD | tar -xf - -C "$src"
    fi
    echo "=== building the ui-build image ==="
    docker build -q -t "$UI_IMAGE" \
        --build-arg "RUST_VERSION=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)" docker/ui-build >/dev/null
    echo "=== building package sets A and B (long: two release builds) ==="
    docker run --rm \
        --mount "type=bind,source=$(host_path "$src"),target=/work" \
        --mount "type=bind,source=$(host_path "$out"),target=/out" \
        -w /work \
        -v arcane-uplink-linux-target:/target \
        -v arcane-uplink-cargo-registry:/usr/local/cargo/registry \
        -v arcane-uplink-rustup:/usr/local/rustup \
        -e CARGO_TARGET_DIR=/target \
        "$UI_IMAGE" bash -c "$BUILD_SCRIPT"
    rm -rf "$src"
}

# ------------------------------------------------------------------- test --
require_set() {
    local dir="$1" ext="$2"
    compgen -G "$dir/$ext/*.$ext" >/dev/null || die "no .$ext in $dir/$ext - run '$0 build' first"
}

# wait_active <container> - Type=notify: `active` means READY=1 was sent.
wait_active() {
    local name="$1" deadline=$(( SECONDS + 90 ))
    while (( SECONDS < deadline )); do
        [[ "$(docker_systemd_state "$name" "$UNIT")" == "active" ]] && return 0
        sleep 1
    done
    docker_systemd_assert_state "$name" "$UNIT" active "agent reaches READY=1" || true
    docker exec "$name" journalctl -u "$UNIT" --no-pager -n 40 >&2 || true
    return 1
}

main_pid() { docker exec "$1" systemctl show -p MainPID --value "$UNIT"; }
running_sha() { cexec "$1" "sha256sum \"/proc/$2/exe\" | cut -d' ' -f1"; }
installed_sha() { cexec "$1" "sha256sum /usr/bin/uplink-agent | cut -d' ' -f1"; }

# pkg_install <kind> <container> <relative package dir>
pkg_install() {
    local kind="$1" name="$2" dir="$3"
    if [[ "$kind" == deb ]]; then
        cexec "$name" "DEBIAN_FRONTEND=noninteractive apt-get install -y /workspace/$dir/deb/*.deb >/dev/null"
    else
        cexec "$name" "dnf install -y -q --nogpgcheck /workspace/$dir/rpm/*.rpm >/dev/null"
    fi
}

pkg_version() {
    if [[ "$1" == deb ]]; then
        docker exec "$2" dpkg-query -W -f='${Version}' arcane-uplink
    else
        docker exec "$2" rpm -q --qf '%{VERSION}' arcane-uplink
    fi
}

# Version of the package files themselves, read on the host-visible mount.
set_version() {
    local kind="$1" dir="$2" name="$3"
    if [[ "$kind" == deb ]]; then
        docker exec "$name" bash -c "dpkg-deb -f /workspace/$dir/deb/*.deb Version"
    else
        docker exec "$name" bash -c "rpm -qp --nosignature --qf '%{VERSION}' /workspace/$dir/rpm/*.rpm"
    fi
}

test_kind() {
    local kind="$1" image bootstrap name
    if [[ "$kind" == deb ]]; then image="$DEB_IMAGE" bootstrap="$DEB_BOOTSTRAP"; else image="$RPM_IMAGE" bootstrap="$RPM_BOOTSTRAP"; fi
    name="arcane-uplink-33-22-$kind"
    require_set "$PKGS_A" "$kind"
    require_set "$PKGS_B" "$kind"
    local started=$SECONDS

    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $kind ($image): running upgrade A -> B ==="
    docker_systemd_start "$name" "$image" "$bootstrap"
    local ver_a ver_b
    ver_a="$(set_version "$kind" "$PKGS_A" "$name")"
    ver_b="$(set_version "$kind" "$PKGS_B" "$name")"
    [[ "$ver_a" != "$ver_b" ]] || die "package sets A and B have the same version ($ver_a)"
    echo "  A=$ver_a B=$ver_b"

    pkg_install "$kind" "$name" "$PKGS_A"
    check "A is the installed version" test "$(pkg_version "$kind" "$name")" = "$ver_a"
    docker_systemd_assert_state "$name" "$UNIT" inactive "fresh install does not auto-start"
    check "fresh install enabled the unit" test "$(docker exec "$name" systemctl is-enabled "$UNIT")" = enabled
    docker exec "$name" systemctl start "$UNIT"
    wait_active "$name"
    ok "agent A reached READY=1 (unit active)"
    local pid_a sha_a
    pid_a="$(main_pid "$name")"
    sha_a="$(installed_sha "$name")"
    check "A's process runs the installed A binary" test "$(running_sha "$name" "$pid_a")" = "$sha_a"
    cexec "$name" "echo preserved > $DATA_MARKER"

    pkg_install "$kind" "$name" "$PKGS_B"
    check "B is the installed version" test "$(pkg_version "$kind" "$name")" = "$ver_b"
    wait_active "$name"
    ok "agent B reached READY=1 after the upgrade"
    local pid_b sha_b
    pid_b="$(main_pid "$name")"
    sha_b="$(installed_sha "$name")"
    check "the unit restarted (new MainPID $pid_a -> $pid_b)" test "$pid_a" != "$pid_b"
    check "the installed binary changed" test "$sha_a" != "$sha_b"
    check "the running process is the new binary" test "$(running_sha "$name" "$pid_b")" = "$sha_b"
    check "unit stays enabled" test "$(docker exec "$name" systemctl is-enabled "$UNIT")" = enabled
    check "data directory contents preserved" test "$(docker exec "$name" cat "$DATA_MARKER")" = preserved
    docker rm -f "$name" >/dev/null

    echo "=== $kind: admin-disabled unit stays disabled across the upgrade ==="
    docker_systemd_start "$name" "$image" "$bootstrap"
    pkg_install "$kind" "$name" "$PKGS_A"
    docker exec "$name" systemctl disable "$UNIT" >/dev/null 2>&1
    pkg_install "$kind" "$name" "$PKGS_B"
    check "B is the installed version" test "$(pkg_version "$kind" "$name")" = "$ver_b"
    check "unit still disabled" test "$(docker exec "$name" systemctl is-enabled "$UNIT" 2>/dev/null || true)" = disabled
    docker_systemd_assert_state "$name" "$UNIT" inactive "disabled unit is not started by the upgrade"
    docker rm -f "$name" >/dev/null
    echo "=== $kind: PASS ($(( SECONDS - started ))s) ==="
}

mode="${1:-all}"
kinds="${2:-both}"
case "$mode" in build | test | all) ;; *) die "usage: $0 [build|test|all] [deb|rpm|both]" ;; esac
case "$kinds" in deb | rpm) kind_list=("$kinds") ;; both) kind_list=(deb rpm) ;; *) die "unknown format '$kinds'" ;; esac

if [[ "$mode" == build || "$mode" == all ]]; then
    started=$SECONDS
    build_packages
    echo "=== build took $(( SECONDS - started ))s ==="
fi
if [[ "$mode" == test || "$mode" == all ]]; then
    for k in "${kind_list[@]}"; do test_kind "$k"; done
    echo "Cross-version upgrade passed for: ${kind_list[*]}"
fi
