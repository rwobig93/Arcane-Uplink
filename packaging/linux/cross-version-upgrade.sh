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
#             - A installs enabled and started; the unit reaches
#               `active` (Type=notify, so only after the agent sent READY=1)
#             - upgrading to B while running restarts the unit onto the new
#               binary: new MainPID, /proc/<pid>/exe is B's agent, package
#               version is B, enabled state and the data dir are preserved
#             - an admin-disabled unit stays disabled and stopped across the
#               upgrade
#           then the desktop app (the `app` checks below)
#   app     the desktop app across A -> B (lib/app-upgrade.sh), in a headless
#           session with the app user in the arcane-uplink group:
#             - deb and rpm, app open, setting on by default: one new app
#               process runs the installed B binary
#             - deb and rpm, `restart_after_update` off: the old process keeps
#               running and no second one starts
#             - with deb, app in the unit systemd generates for an XDG
#               autostart entry: one new process runs the B binary and outlives
#               the old one. `app autostart` runs this check alone
#   all     build, then test (default)
#   release upgrades REAL published packages to a candidate. FROM_RELEASE holds
#           one or more tags (default "v0.1.0 v0.5.0"). Each tag's deb/rpm is
#           downloaded from the project's generic package registry into
#           temp/cross-upgrade/published/<version>, its sha256 and minisign
#           signature are verified (`cargo xtask verify-signature`), then in
#           the privileged systemd containers: the published package installs
#           and the unit reaches `active`; the candidate (the flat CI `dist/`
#           directory, ARCANE_CANDIDATE_DIR) installs over it; and the script
#           asserts the unit is active on the new binary with a new MainPID,
#           enabled state, the marker file and store.db rows survived (every
#           table keeps at least its row count), the polkit action, rule and .pkla
#           files verify against the candidate, and no file the old package
#           owned is left on disk without belonging to the candidate. An
#           admin-disabled unit must stay disabled and stopped. The upgrade
#           the in-app updater performs (privileged update helper) is not
#           exercised here; see packaging/windows/README.md "Upgrade from
#           published releases" for the manual in-app leg.
#

# The agent has no --version flag, so "runs the new binary" is proven by
# comparing the sha256 of /proc/<MainPID>/exe with the installed file and
# with the sha256 of A's binary (which must differ), plus the package
# manager's version.
#
# Prerequisites: docker (privileged), tar. Test mode needs the package sets
# under the repo (they are mounted at /workspace).
# Usage: packaging/linux/cross-version-upgrade.sh [build|test|app|all|release] [deb|rpm|both]
#        packaging/linux/cross-version-upgrade.sh app autostart
#   FROM_RELEASE                   space or comma separated tags (release mode)
#   ARCANE_CANDIDATE_DIR           repo-relative flat dir with the candidate
#                                  arcane-uplink_<ver>_linux_{amd64.deb,x86_64.rpm}
#                                  (release mode, default dist)
#   ARCANE_RELEASE_BASE            package registry base URL (release mode)
#   ARCANE_SKIP_SIGNATURE=1        skip the minisign check (sha256 still runs)
#   ARCANE_PKGS_A / ARCANE_PKGS_B  repo-relative dirs holding deb/ and rpm/
#                                  (default temp/cross-upgrade/pkgs/{A,B})
#   ARCANE_SOURCE                  head (default) or worktree, build mode only
#   ARCANE_DEB_IMAGE / ARCANE_RPM_IMAGE  default debian:13 / fedora:latest
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
# shellcheck source=packaging/linux/lib/app-upgrade.sh
. "$SCRIPT_DIR/lib/app-upgrade.sh"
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
    wait_active "$name"
    check "fresh install enabled the unit" test "$(docker exec "$name" systemctl is-enabled "$UNIT")" = enabled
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
    docker exec "$name" systemctl disable --now "$UNIT" >/dev/null 2>&1
    pkg_install "$kind" "$name" "$PKGS_B"
    check "B is the installed version" test "$(pkg_version "$kind" "$name")" = "$ver_b"
    check "unit still disabled" test "$(docker exec "$name" systemctl is-enabled "$UNIT" 2>/dev/null || true)" = disabled
    docker_systemd_assert_state "$name" "$UNIT" inactive "disabled unit is not started by the upgrade"
    docker rm -f "$name" >/dev/null
    echo "=== $kind: PASS ($(( SECONDS - started ))s) ==="
}

# ---------------------------------------------------------------- release --
RELEASE_BASE="${ARCANE_RELEASE_BASE:-https://gitlab.wobig.tech/api/v4/projects/104/packages/generic/arcane-uplink}"
CANDIDATE_DIR="${ARCANE_CANDIDATE_DIR:-dist}"
PUBLISHED_DIR="$WORK_DIR/published"
DATA_DIR=/var/lib/arcane-uplink
POLKIT_FILES=(/usr/share/polkit-1/actions/dev.arcaneuplink.policy /usr/share/polkit-1/rules.d/50-arcane-uplink.rules
    /var/lib/polkit-1/localauthority/10-vendor.d/dev.arcaneuplink.pkla)

# Published asset name for <kind> and version (the release contract names).
asset_name() {
    if [[ "$1" == deb ]]; then echo "arcane-uplink_$2_linux_amd64.deb"; else echo "arcane-uplink_$2_linux_x86_64.rpm"; fi
}

# fetch_published <kind> <version>: download, then verify sha256 and signature.
fetch_published() {
    local kind="$1" ver="$2" dir name
    dir="$PUBLISHED_DIR/$ver/$kind"
    name="$(asset_name "$kind" "$ver")"
    mkdir -p "$dir"
    local asset
    for asset in "$name" "$name.sha256" "$name.sig"; do
        [[ -s "$dir/$asset" ]] || curl -fsSL --retry 3 -o "$dir/$asset" "$RELEASE_BASE/$ver/$asset" \
            || die "could not download $RELEASE_BASE/$ver/$asset"
    done
    local want got
    want="$(awk '{print tolower($1)}' "$dir/$name.sha256" | head -n1)"
    got="$(sha256sum "$dir/$name" | cut -d' ' -f1)"
    [[ "$want" == "$got" ]] || die "sha256 mismatch for $name (published $want, downloaded $got)"
    ok "$name sha256 matches the published checksum"
    if [[ "${ARCANE_SKIP_SIGNATURE:-0}" == 1 ]]; then
        echo "  skip - minisign check for $name (ARCANE_SKIP_SIGNATURE=1)"
    else
        cargo run -q --locked -p xtask -- verify-signature "$dir/$name" >/dev/null \
            || die "minisign verification failed for $name"
        ok "$name verifies against packaging/updater/updater.pub"
    fi
}

# Version of the candidate package for <kind>, from its own metadata.
candidate_version() {
    local kind="$1" file
    file="$(compgen -G "$CANDIDATE_DIR/arcane-uplink_*_linux_*.$kind" | head -n1)" \
        || die "no candidate .$kind in $CANDIDATE_DIR"
    [[ -n "$file" ]] || die "no candidate .$kind in $CANDIDATE_DIR"
    basename "$file" | sed -E 's/^arcane-uplink_(.+)_linux_.*/\1/'
}

# Installs the tools the data assertions need inside a container.
install_data_tools() {
    if [[ "$1" == deb ]]; then
        cexec "$2" "DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends sqlite3 >/dev/null"
    else
        cexec "$2" "dnf install -y -q sqlite >/dev/null"
    fi
    docker exec -i "$2" tee /usr/local/bin/store-counts >/dev/null <<'EOF'
#!/bin/sh
# Prints "<table>=<rows>" for every table of the agent's store.
db="$(find /var/lib/arcane-uplink -name store.db | head -n1)"
[ -n "$db" ] || { echo "no store.db under /var/lib/arcane-uplink" >&2; exit 1; }
sqlite3 -readonly "$db" "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name" |
while read -r t; do
    echo "$t=$(sqlite3 -readonly "$db" "SELECT COUNT(*) FROM \"$t\"")"
done
EOF
    docker exec "$2" chmod 755 /usr/local/bin/store-counts
}

# Package-owned non-directory paths, one per line, sorted. Reads either an
# installed package or a package file so old and new sets are comparable.
owned_files() {
    local kind="$1" name="$2" target="$3"
    if [[ "$kind" == deb ]]; then
        if [[ "$target" == installed ]]; then
            cexec "$name" "dpkg -L arcane-uplink | sort -u"
        else
            cexec "$name" "dpkg-deb --fsys-tarfile $target | tar -t | sed -e 's#^\\.##' -e 's#/\$##' | sort -u"
        fi
    else
        if [[ "$target" == installed ]]; then
            cexec "$name" "rpm -ql arcane-uplink | sort -u"
        else
            cexec "$name" "rpm -qlp --nosignature $target | sort -u"
        fi
    fi
}

# counts_not_below <before> <after>: every table before is present after with
# at least as many rows.
counts_not_below() {
    local before="$1" after="$2" line table n m status=0
    while IFS='=' read -r table n; do
        [[ -n "$table" ]] || continue
        m="$(grep -m1 "^$table=" <<<"$after" | cut -d= -f2 || true)"
        if [[ -z "$m" || "$m" -lt "$n" ]]; then
            echo "  FAIL - table $table: $n rows before, ${m:-missing} after" >&2
            status=1
        fi
    done <<<"$before"
    return $status
}

# release_leg <kind> <from-version> <candidate-version>
release_leg() {
    local kind="$1" from="$2" to="$3" image bootstrap name
    if [[ "$kind" == deb ]]; then image="$DEB_IMAGE" bootstrap="$DEB_BOOTSTRAP"; else image="$RPM_IMAGE" bootstrap="$RPM_BOOTSTRAP"; fi
    name="arcane-uplink-29-5-$kind"
    local old_dir="$PUBLISHED_DIR/$from/$kind" old_pkg cand_pkg started=$SECONDS
    old_pkg="/workspace/$old_dir/$(asset_name "$kind" "$from")"
    cand_pkg="/workspace/$CANDIDATE_DIR/$(asset_name "$kind" "$to")"
    [[ -f "$CANDIDATE_DIR/$(asset_name "$kind" "$to")" ]] || die "candidate $(asset_name "$kind" "$to") missing in $CANDIDATE_DIR"

    docker rm -f "$name" >/dev/null 2>&1 || true
    echo "=== $kind ($image): published $from -> candidate $to ==="
    docker_systemd_start "$name" "$image" "$bootstrap"
    install_data_tools "$kind" "$name"

    if [[ "$kind" == deb ]]; then
        cexec "$name" "DEBIAN_FRONTEND=noninteractive apt-get install -y $old_pkg >/dev/null"
    else
        cexec "$name" "dnf install -y -q --nogpgcheck $old_pkg >/dev/null"
    fi
    check "published $from is installed" test "$(pkg_version "$kind" "$name")" = "${from}"
    wait_active "$name"
    check "published install enabled the unit" test "$(docker exec "$name" systemctl is-enabled "$UNIT")" = enabled
    local pid_old sha_old counts_old files_old
    pid_old="$(main_pid "$name")"
    sha_old="$(installed_sha "$name")"
    # Let the agent write its first samples, then snapshot the rows.
    sleep 15
    counts_old="$(docker exec "$name" store-counts)"
    [[ -n "$counts_old" ]] || die "store.db has no tables after 15s of the published agent"
    cexec "$name" "echo preserved > $DATA_MARKER"
    files_old="$(owned_files "$kind" "$name" installed)"

    if [[ "$kind" == deb ]]; then
        cexec "$name" "DEBIAN_FRONTEND=noninteractive apt-get install -y $cand_pkg >/dev/null"
    else
        cexec "$name" "dnf install -y -q --nogpgcheck $cand_pkg >/dev/null"
    fi
    check "candidate $to is installed" test "$(pkg_version "$kind" "$name")" = "$to"
    wait_active "$name"
    local pid_new sha_new
    pid_new="$(main_pid "$name")"
    sha_new="$(installed_sha "$name")"
    check "the unit restarted (MainPID $pid_old -> $pid_new)" test "$pid_old" != "$pid_new"
    check "the installed binary changed" test "$sha_old" != "$sha_new"
    check "the running process is the candidate binary" test "$(running_sha "$name" "$pid_new")" = "$sha_new"
    check "unit stays enabled" test "$(docker exec "$name" systemctl is-enabled "$UNIT")" = enabled
    check "data directory marker preserved" test "$(docker exec "$name" cat "$DATA_MARKER")" = preserved
    local socket
    for socket in arcane-uplink-act.socket arcane-uplink-smart.socket; do
        check "$socket enabled and active (absent from older releases)" \
            test "$(docker exec "$name" systemctl is-enabled "$socket" 2>/dev/null || true)/$(docker exec "$name" systemctl is-active "$socket" 2>/dev/null || true)" = enabled/active
    done
    check "store.db rows preserved (no table lost rows)" counts_not_below "$counts_old" "$(docker exec "$name" store-counts)"

    local f
    for f in "${POLKIT_FILES[@]}"; do
        check "polkit file present: $f" docker exec "$name" test -f "$f"
    done
    if [[ "$kind" == deb ]]; then
        check "package files verify against the candidate (dpkg --verify)" \
            test -z "$(docker exec "$name" dpkg --verify arcane-uplink 2>&1 | grep -v ' c ' || true)"
    else
        check "package files verify against the candidate (rpm -V)" \
            test -z "$(docker exec "$name" rpm -V arcane-uplink 2>&1 | grep -v ' c ' || true)"
    fi

    # Files the old package owned that the candidate no longer ships must be
    # gone (modified conffiles are the only legitimate leftovers).
    local files_new leftovers=""
    files_new="$(owned_files "$kind" "$name" installed)"
    while IFS= read -r f; do
        [[ -n "$f" ]] || continue
        grep -qxF "$f" <<<"$files_new" && continue
        if docker exec "$name" test -f "$f" && ! docker exec "$name" test -L "$f" -o -d "$f"; then
            [[ "$f" == /etc/* ]] || leftovers+="$f "
        fi
    done <<<"$files_old"
    check "no file of $from is left behind${leftovers:+ ($leftovers)}" test -z "$leftovers"
    docker rm -f "$name" >/dev/null

    echo "=== $kind: admin-disabled unit stays disabled across published $from -> $to ==="
    docker_systemd_start "$name" "$image" "$bootstrap"
    if [[ "$kind" == deb ]]; then
        cexec "$name" "DEBIAN_FRONTEND=noninteractive apt-get install -y $old_pkg >/dev/null"
    else
        cexec "$name" "dnf install -y -q --nogpgcheck $old_pkg >/dev/null"
    fi
    docker exec "$name" systemctl disable --now "$UNIT" >/dev/null 2>&1
    if [[ "$kind" == deb ]]; then
        cexec "$name" "DEBIAN_FRONTEND=noninteractive apt-get install -y $cand_pkg >/dev/null"
    else
        cexec "$name" "dnf install -y -q --nogpgcheck $cand_pkg >/dev/null"
    fi
    check "candidate $to is installed" test "$(pkg_version "$kind" "$name")" = "$to"
    check "unit still disabled" test "$(docker exec "$name" systemctl is-enabled "$UNIT" 2>/dev/null || true)" = disabled
    docker_systemd_assert_state "$name" "$UNIT" inactive "disabled unit is not started by the upgrade"
    docker rm -f "$name" >/dev/null
    echo "=== $kind $from -> $to: PASS ($(( SECONDS - started ))s) ==="
}

run_release() {
    local tags="${FROM_RELEASE:-v0.1.0 v0.5.0}" tag kind ver to
    tags="${tags//,/ }"
    command -v curl >/dev/null || die "curl not found"
    for kind in "${kind_list[@]}"; do
        to="$(candidate_version "$kind")"
        for tag in $tags; do
            ver="${tag#v}"
            [[ "$ver" != "$to" ]] || die "candidate version $to equals published $tag"
            fetch_published "$kind" "$ver"
            release_leg "$kind" "$ver" "$to"
        done
    done
    echo "Published-release upgrade passed for: ${kind_list[*]} from ${tags}"
}

mode="${1:-all}"
kinds="${2:-both}"
case "$mode" in build | test | app | all | release) ;; *) die "usage: $0 [build|test|app|all|release] [deb|rpm|both]" ;; esac
case "$kinds" in deb | rpm) kind_list=("$kinds") ;; both) kind_list=(deb rpm) ;; autostart) kind_list=(deb) ;; *) die "unknown format '$kinds'" ;; esac
[[ "$kinds" != autostart || "$mode" == app ]] || die "autostart goes with app only"

if [[ "$mode" == release ]]; then
    run_release
    exit 0
fi
if [[ "$mode" == build || "$mode" == all ]]; then
    started=$SECONDS
    build_packages
    echo "=== build took $(( SECONDS - started ))s ==="
fi
if [[ "$mode" == test || "$mode" == all ]]; then
    for k in "${kind_list[@]}"; do test_kind "$k"; done
fi
if [[ "$mode" == test || "$mode" == app || "$mode" == all ]]; then
    trap app_cleanup EXIT
    if [[ "$kinds" == autostart ]]; then
        require_set "$PKGS_A" deb
        require_set "$PKGS_B" deb
        app_autostart_leg
    else
        for k in "${kind_list[@]}"; do test_app "$k"; done
    fi
    echo "Cross-version upgrade passed for: ${kind_list[*]}"
fi
