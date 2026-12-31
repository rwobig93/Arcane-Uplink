#!/usr/bin/env bash
# Proves the deb/rpm maintainer-script *upgrade contract*:
#
#   fresh install                      -> unit enabled and started
#   upgrade of an admin-disabled unit  -> unit stays disabled
#   upgrade while the unit is running  -> unit is running afterwards,
#                                         on the NEW files (MainPID changes)
#   upgrade while the unit is stopped  -> unit is still stopped afterwards
#   downgrade                          -> allowed, with a warning
#   remove                             -> unit stopped
#   restart, stop and upgrade          -> /run/arcane-uplink is the same folder
#   remove                             -> /run/arcane-uplink is gone
#
# for the rpm's read access to /etc/sudoers.d:
#
#   fresh install and every upgrade    -> exactly one entry for the account
#   remove                             -> entry gone, the folder as before
#   remove, administrator's own entry  -> that entry stays
#   systemd-tmpfiles fails for it      -> warning, install goes on
#
# and, for the sockets of the root helpers (arcane-uplink-act.socket,
# arcane-uplink-smart.socket):
#
#   fresh install and every upgrade    -> socket enabled and listening
#   remove                             -> socket stopped and not enabled
#
# Unlike test-matrix.sh this needs NO package build output. It assembles
# throwaway v1/v2/v3 packages *around the real maintainer scripts*
# (packaging/linux/agent/debian/{postinst,prerm,postrm},
# packaging/linux/agent/rpm/{post_install,pre_remove,post_remove}.sh and
# packaging/linux/agent/scripts/common.sh, all copied in byte-for-byte) and
# runs genuine `dpkg -i` / `rpm -U` upgrades against them inside a
# privileged systemd container. Real dpkg and real rpm therefore decide the
# scriptlet ORDER and the `$1`/`$2` arguments - the exact thing the first
# attempt got wrong:
#   * deb: old prerm(upgrade) -> unpack -> new postinst(configure <oldver>)
#   * rpm: new %pre -> unpack -> new %post -> old %preun -> old %postun
# The upgrades only go up (1.0.0 -> 2.0.0 -> 3.0.0); one downgrade after
# them (rpm needs --oldpackage) checks that it warns and still succeeds.
#
# WHAT THIS DOES NOT COVER (use test-matrix.sh with real bundles for these):
#   * the real agent binary. The unit shipped here is the real one with
#     Type=, ExecStart= and WatchdogSec= rewritten so a stub can reach
#     `active` (the real unit is Type=notify + watchdog and would never come
#     up behind a stub). Every hardening directive is kept as shipped. Unit
#     correctness itself is verify-units.sh's `systemd-analyze verify` job.
#   * the package builders wiring these files into the right slots - asserted
#     statically from build-packages.sh and crates/uplink-app/Cargo.toml, see
#     assert_bundler_wiring below.
#   * cross-distro coverage (debian:13 + fedora:latest only).
#
# Prerequisites: docker.
# Usage: packaging/linux/scriptlet-upgrade-test.sh [deb|rpm|both]
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
cd "$SCRIPT_DIR/../.."

ARCANE_REPO_ROOT="$(arcane_repo_root)"
UNIT="arcane-uplink-agent.service"
HELPER_SOCKETS=(arcane-uplink-act.socket arcane-uplink-smart.socket)
DEB_IMAGE="${ARCANE_DEB_IMAGE:-debian:13}"
RPM_IMAGE="${ARCANE_RPM_IMAGE:-fedora:latest}"
# Neither the debian:* nor the fedora:* base image ships systemd, so there
# is no /sbin/init for PID 1 - install one first (see docker_systemd_start).
# Keep these minimal: they run before systemd exists, so every second spent
# here is a second the readiness poll is waiting on. `dpkg-deb` ships in
# `dpkg` itself (no dpkg-dev needed - that would drag in perl and binutils);
# `rpmbuild` genuinely needs rpm-build, installed after boot instead.
DEB_BOOTSTRAP='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus >/dev/null'
RPM_BOOTSTRAP='dnf install -y -q systemd >/dev/null'

ok() { echo "  ok   - $*"; }
fail() { echo "  FAIL - $*" >&2; return 1; }

assert_state() { docker_systemd_assert_state "$1" "$UNIT" "$2" "$3"; }
# assert_socket <container> <active|inactive> <what>: active also means
# enabled, inactive also means not enabled. Checks every helper socket.
assert_socket() {
    local name="$1" expected="$2" what="$3" socket
    for socket in "${HELPER_SOCKETS[@]}"; do
        docker_systemd_assert_state "$name" "$socket" "$expected" "$what"
        if docker exec "$name" systemctl is-enabled "$socket" >/dev/null 2>&1; then
            [[ "$expected" == active ]] || fail "$what: $socket is still enabled"
        else
            [[ "$expected" == inactive ]] || fail "$what: $socket is not enabled"
        fi
        ok "$what: $socket enablement matches"
    done
}
cexec() { docker exec "$1" bash -euo pipefail -c "$2"; }

RUN_FOLDER=/run/arcane-uplink
run_folder_id() { docker exec "$1" stat -c %i "$RUN_FOLDER" | tr -d '\r'; }
# assert_run_folder <container> <inode> <what>: a sandbox that is already
# running only keeps reaching the agent through the folder it started with.
assert_run_folder() {
    local now
    now="$(run_folder_id "$1" || true)"
    if [[ -n "$now" && "$now" == "$2" ]]; then
        ok "$3 keeps $RUN_FOLDER"
    else
        fail "$3 replaced or deleted $RUN_FOLDER (inode $2 -> ${now:-none})"
    fi
}

SUDOERS_DIR=/etc/sudoers.d
# Set by the rpm leg only: the deb ships no access entry.
CHECK_SUDOERS=0
# assert_sudoers <container> <number of entries for the account> <what>
assert_sudoers() {
    [[ "$CHECK_SUDOERS" == 1 ]] || return 0
    local found
    found="$(docker exec "$1" getfacl -cp "$SUDOERS_DIR" | grep -c '^user:arcane-uplink:r-x' || true)"
    if [[ "$found" == "$2" ]]; then
        ok "$3: $found access entry on $SUDOERS_DIR"
    else
        fail "$3: $found access entries on $SUDOERS_DIR, expected $2"
    fi
}
# assert_sudoers_untouched <container> <what>: no access list left, the mode and
# the package verification of the folder as before.
assert_sudoers_untouched() {
    # One && chain: set -e ignores a failing `!`. rpm -V exits non-zero
    # whenever it reports something, so its output is taken first.
    cexec "$1" "verify=\$(rpm -V sudo || true)
        [[ \$(stat -c %a:%U:%G $SUDOERS_DIR) == 750:root:root ]] &&
        ! getfacl -cp $SUDOERS_DIR | grep -qE '^(mask|default)|^(user|group):[^:]+:' &&
        ! grep -q ' $SUDOERS_DIR\$' <<<\"\$verify\"" || fail "$2: $SUDOERS_DIR is not as before"
    ok "$2 leaves $SUDOERS_DIR as before"
}

# --- static check: the scripts are wired into the slots we reason about ---
# Everything below assumes postinst/prerm/postrm land in the deb's control
# slots of the same name (packaging/linux/build-packages.sh adds them, since
# cargo-packager cannot) and post_install/pre_remove/post_remove.sh become
# the rpm's %post/%preun/%postun (cargo-generate-rpm metadata in
# crates/uplink-app/Cargo.toml). If those are ever re-pointed the container
# runs would keep passing while the shipped package regressed, so pin it here.
assert_bundler_wiring() {
    local builder="packaging/linux/build-packages.sh" manifest="crates/uplink-app/Cargo.toml"
    local missing=0 pair key path
    echo "=== bundler wiring ($builder, $manifest) ==="
    # shellcheck disable=SC2016 # the install line is matched literally
    if grep -qxF 'readonly DEBIAN_SCRIPTS=(postinst prerm postrm)' "$builder" &&
        grep -qF 'install -m 0755 "packaging/linux/agent/debian/$script" "$work/pkg/DEBIAN/$script"' "$builder"; then
        ok "deb postinst/prerm/postrm -> packaging/linux/agent/debian/<same name>"
    else
        echo "  FAIL - $builder does not install debian/{postinst,prerm,postrm} into DEBIAN/" >&2
        missing=1
    fi
    for pair in \
        'post_install_script:packaging/linux/agent/rpm/post_install.sh' \
        'pre_uninstall_script:packaging/linux/agent/rpm/pre_remove.sh' \
        'post_uninstall_script:packaging/linux/agent/rpm/post_remove.sh'
    do
        key="${pair%%:*}"; path="${pair#*:}"
        if grep -qxF "$key = \"../../$path\"" "$manifest"; then
            ok "rpm $key -> $path"
        else
            echo "  FAIL - rpm $key does not point at $path" >&2
            missing=1
        fi
    done
    path="packaging/linux/agent/tmpfiles.d/arcane-uplink-sudoers.conf"
    if grep -qF "{ source = \"../../$path\", dest = \"/usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf\"" "$manifest"; then
        ok "rpm ships $path"
    else
        echo "  FAIL - the rpm assets do not ship $path" >&2
        missing=1
    fi
    [[ $missing -eq 0 ]] || return 1
}

# ------------------------------------------------ container-side helpers --
# Shared by both package builders. Single-quoted here so the *container's*
# bash does the expanding.
STUBS='
# The real unit with only the three directives a stub cannot satisfy
# rewritten: Type=notify (nothing to sd_notify with), ExecStart=, and
# WatchdogSec= (systemd would kill an un-pinging stub after 30s and
# Restart=on-failure would then flap it). All hardening kept as shipped.
stub_unit() {
    sed -e "s#^Type=notify\$#Type=exec#" \
        -e "s#^ExecStart=.*#ExecStart=/usr/bin/uplink-agent#" \
        -e "s#^WatchdogSec=.*#\# WatchdogSec removed by scriptlet-upgrade-test.sh#" \
        /workspace/crates/uplink-agent/dist/linux/arcane-uplink-agent.service > "$1"
    chmod 644 "$1"
}
# The helper sockets and templates as shipped; the stub binary behind
# ExecStart is never started because nothing connects.
helper_units() {
    for helper in act smart; do
        for unit in "arcane-uplink-$helper.socket" "arcane-uplink-$helper@.service"; do
            install -m644 "/workspace/crates/uplink-agent/dist/linux/$unit" "$1/$unit"
        done
    done
}
# Announces its version on stdout so journalctl shows which build the
# currently-running service came from.
stub_agent() {
    printf "#!/bin/sh\necho \"stub uplink-agent %s starting\"\nexec sleep infinity\n" "$2" > "$1"
    chmod 755 "$1"
}
'

DEB_BUILD='
build_deb() {
    v="$1"; root="/tmp/debroot-$v"; S=/workspace/packaging/linux/agent
    rm -rf "$root"
    mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/lib/systemd/system" \
             "$root/usr/lib/sysusers.d" "$root/usr/lib/tmpfiles.d" \
             "$root/usr/lib/arcane-uplink"
    install -m755 "$S/debian/postinst" "$root/DEBIAN/postinst"
    install -m755 "$S/debian/prerm"    "$root/DEBIAN/prerm"
    install -m755 "$S/debian/postrm"   "$root/DEBIAN/postrm"
    install -m644 "$S/scripts/common.sh" "$root/usr/lib/arcane-uplink/packaging-common.sh"
    install -m644 "$S/sysusers.d/arcane-uplink.conf" "$root/usr/lib/sysusers.d/arcane-uplink.conf"
    install -m644 "$S/tmpfiles.d/arcane-uplink.conf" "$root/usr/lib/tmpfiles.d/arcane-uplink.conf"
    stub_unit  "$root/usr/lib/systemd/system/arcane-uplink-agent.service"
    helper_units  "$root/usr/lib/systemd/system"
    stub_agent "$root/usr/bin/uplink-agent" "$v"
    cat > "$root/DEBIAN/control" <<CTL
Package: arcane-uplink
Version: $v
Section: admin
Priority: optional
Architecture: all
Maintainer: arcane-uplink packaging tests <noreply@example.invalid>
Description: scriptlet-upgrade-test stand-in for the real arcane-uplink package
 Carries the real Debian maintainer scripts around a stub binary and unit.
CTL
    dpkg-deb --build "$root" "/tmp/arcane-uplink_${v}_all.deb" >/dev/null
}
'

RPM_BUILD='
build_rpm() {
    v="$1"; root="/tmp/rpmroot-$v"; S=/workspace/packaging/linux/agent
    rm -rf "$root"
    mkdir -p "$root/usr/bin" "$root/usr/lib/systemd/system" \
             "$root/usr/lib/sysusers.d" "$root/usr/lib/tmpfiles.d"
    install -m644 "$S/sysusers.d/arcane-uplink.conf" "$root/usr/lib/sysusers.d/arcane-uplink.conf"
    install -m644 "$S/tmpfiles.d/arcane-uplink.conf" "$root/usr/lib/tmpfiles.d/arcane-uplink.conf"
    install -m644 "$S/tmpfiles.d/arcane-uplink-sudoers.conf" "$root/usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf"
    stub_unit  "$root/usr/lib/systemd/system/arcane-uplink-agent.service"
    helper_units  "$root/usr/lib/systemd/system"
    stub_agent "$root/usr/bin/uplink-agent" "$v"

    # cargo-generate-rpm writes these bodies straight into the rpm header,
    # where no spec macro expansion happens. rpmbuild DOES expand macros, and
    # our scripts legitimately contain %post/%preun/%postun in comments -
    # double every % so rpmbuild emits the file verbatim instead.
    mkdir -p /tmp/spec
    {
        echo "Name:      arcane-uplink"
        echo "Version:   $v"
        echo "Release:   1"
        echo "Summary:   scriptlet-upgrade-test stand-in for arcane-uplink"
        echo "License:   MIT"
        echo "BuildArch: noarch"
        echo "%description"
        echo "Carries the real rpm scriptlets around a stub binary and unit."
        echo "%install"
        echo "cp -a $root/. %{buildroot}/"
        echo "%files"
        echo "/usr/bin/uplink-agent"
        echo "/usr/lib/systemd/system/arcane-uplink-agent.service"
        echo "/usr/lib/systemd/system/arcane-uplink-act.socket"
        echo "/usr/lib/systemd/system/arcane-uplink-act@.service"
        echo "/usr/lib/systemd/system/arcane-uplink-smart.socket"
        echo "/usr/lib/systemd/system/arcane-uplink-smart@.service"
        echo "/usr/lib/sysusers.d/arcane-uplink.conf"
        echo "/usr/lib/tmpfiles.d/arcane-uplink.conf"
        echo "/usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf"
        echo "%post"
        sed "s/%/%%/g" "$S/rpm/post_install.sh"
        echo "%preun"
        sed "s/%/%%/g" "$S/rpm/pre_remove.sh"
        echo "%postun"
        sed "s/%/%%/g" "$S/rpm/post_remove.sh"
    } > "/tmp/spec/arcane-uplink-$v.spec"

    rpmbuild -bb --quiet \
        --define "_topdir /tmp/rpmbuild" \
        --define "_rpmdir /tmp" \
        --define "_rpmfilename arcane-uplink-$v.rpm" \
        "/tmp/spec/arcane-uplink-$v.spec" >/dev/null
}
'

# ------------------------------------------------------- the contract ----
# run_upgrade_contract <container> <install-v1> <upgrade-v2> <upgrade-v3> <remove>
#     <downgrade-to-v2> <log of the last upgrade>
# Each command string is run verbatim inside the container.
run_upgrade_contract() {
    local name="$1" install_v1="$2" upgrade_v2="$3" upgrade_v3="$4" remove_cmd="$5"
    local downgrade_cmd="$6" upgrade_log="$7"
    local before after folder

    echo "--- 1. fresh install must enable and start ---"
    cexec "$name" "$install_v1"
    assert_state "$name" active "fresh install starts the service"
    if docker exec "$name" systemctl is-enabled "$UNIT" >/dev/null 2>&1; then
        ok "fresh install enables the unit"
    else
        fail "fresh install did not enable the unit"
    fi
    assert_socket "$name" active "fresh install"
    assert_sudoers "$name" 1 "fresh install"

    echo "--- 2. upgrade while RUNNING must stay running (regression) ---"
    docker exec "$name" systemctl start "$UNIT"
    assert_state "$name" active "precondition: running before upgrade"
    # An administrator who disabled the unit (while leaving it running) must
    # not have it re-enabled by the upgrade.
    docker exec "$name" systemctl disable "$UNIT" >/dev/null 2>&1
    if docker exec "$name" systemctl is-enabled "$UNIT" >/dev/null 2>&1; then
        fail "precondition: unit should be disabled before upgrade"
    fi
    folder="$(run_folder_id "$name")"
    docker exec "$name" systemctl restart "$UNIT"
    assert_run_folder "$name" "$folder" "restart"
    before="$(docker exec "$name" systemctl show -p MainPID --value "$UNIT" | tr -d '\r')"
    cexec "$name" "$upgrade_v2"
    assert_state "$name" active "upgrade leaves a running service running"
    after="$(docker exec "$name" systemctl show -p MainPID --value "$UNIT" | tr -d '\r')"
    if [[ "$before" != "$after" ]]; then
        ok "service really was restarted onto the new files (MainPID $before -> $after)"
    else
        fail "MainPID unchanged ($before): never restarted, still running the OLD binary"
    fi
    if docker exec "$name" systemctl is-enabled "$UNIT" >/dev/null 2>&1; then
        fail "upgrade re-enabled a unit the administrator disabled"
    fi
    ok "upgrade keeps a disabled unit disabled"
    assert_run_folder "$name" "$folder" "upgrade while running"
    assert_socket "$name" active "upgrade while running"
    assert_sudoers "$name" 1 "upgrade while running"
    # Independent confirmation of which build is live: the stub logs its own
    # version at startup.
    docker exec "$name" bash -lc "journalctl -u $UNIT --no-pager | grep -o 'stub uplink-agent [0-9.]* starting' | tail -1" \
        | sed 's/^/  ..   journal: /'

    echo "--- 3. upgrade while DELIBERATELY STOPPED must stay stopped ---"
    docker exec "$name" systemctl stop "$UNIT"
    assert_state "$name" inactive "precondition: admin stopped the service"
    assert_run_folder "$name" "$folder" "stop"
    cexec "$name" "$upgrade_v3"
    assert_state "$name" inactive "upgrade must not start a deliberately stopped service"
    assert_socket "$name" active "upgrade while stopped"
    assert_sudoers "$name" 1 "upgrade while stopped"
    assert_run_folder "$name" "$folder" "upgrade while stopped"

    echo "--- 3b. an older version installs as before, with a warning ---"
    local log="/tmp/downgrade.log" copy="/var/lib/arcane-uplink/store.db.pre-upgrade"
    if docker exec "$name" grep -q "older than" "$upgrade_log"; then
        fail "an upgrade warned about an older version"
    fi
    ok "an upgrade does not warn"
    cexec "$name" "mkdir -p ${copy%/*} && touch $copy"
    cexec "$name" "$downgrade_cmd >$log 2>&1 || { cat $log; exit 1; }"
    cexec "$name" "grep -q 'older than 3.0.0' $log && grep -qF '$copy' $log || { cat $log; exit 1; }"
    ok "downgrade succeeds, warns and names the database copy"
    assert_state "$name" inactive "downgrade keeps a stopped service stopped"

    echo "--- 4. remove must stop the service ---"
    docker exec "$name" systemctl start "$UNIT"
    assert_state "$name" active "precondition: running before remove"
    cexec "$name" "$remove_cmd"
    if docker exec "$name" systemctl is-active "$UNIT" >/dev/null 2>&1; then
        fail "still active after remove"
    fi
    ok "remove stops the service"
    if docker exec "$name" test -e "$RUN_FOLDER"; then
        fail "remove left $RUN_FOLDER behind"
    fi
    ok "remove deletes $RUN_FOLDER"
    assert_socket "$name" inactive "remove"
    assert_sudoers "$name" 0 "remove"
}

# run_sudoers_contract <container>: the cases the upgrade contract does not
# reach. Needs the package removed and leaves it removed.
run_sudoers_contract() {
    local name="$1" rpm="/tmp/arcane-uplink-1.0.0.rpm" log=/tmp/sudoers.log

    echo "--- 5. remove keeps the administrator's own entry ---"
    assert_sudoers_untouched "$name" "remove"
    cexec "$name" "rpm -U --nosignature $rpm >/dev/null 2>&1; setfacl -m u:daemon:r-x $SUDOERS_DIR"
    assert_sudoers "$name" 1 "install beside another entry"
    cexec "$name" "rpm -e arcane-uplink"
    assert_sudoers "$name" 0 "remove beside another entry"
    cexec "$name" "getfacl -cp $SUDOERS_DIR | grep -qx 'user:daemon:r-x'" ||
        fail "remove took the administrator's entry"
    ok "remove keeps the administrator's entry"
    cexec "$name" "setfacl -b $SUDOERS_DIR"

    echo "--- 6. a failing systemd-tmpfiles does not stop the install ---"
    cexec "$name" 'real="$(command -v systemd-tmpfiles)"
        mv "$real" "$real.real"
        printf "#!/bin/sh\ncase \"\$*\" in *sudoers*) exit 1 ;; esac\nexec %s.real \"\$@\"\n" "$real" >"$real"
        chmod 755 "$real"'
    cexec "$name" "rpm -U --nosignature $rpm >$log 2>&1 || { cat $log; exit 1; }"
    cexec "$name" "grep -q 'could not give the service read access' $log || { cat $log; exit 1; }"
    ok "the failure is a warning"
    assert_state "$name" active "the install goes on to start the service"
    # No count here: systemd's own file trigger runs `systemd-tmpfiles --create`
    # after the transaction, which the stub lets through.
    cexec "$name" 'real="$(command -v systemd-tmpfiles)"; mv "$real.real" "$real"; rpm -e arcane-uplink'
    assert_sudoers_untouched "$name" "remove"
}

test_deb() {
    local name="arcane-uplink-13-3-scriptlet-deb"
    echo "=== deb ($DEB_IMAGE) ==="
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker_systemd_start "$name" "$DEB_IMAGE" "$DEB_BOOTSTRAP"
    cexec "$name" "$STUBS$DEB_BUILD
        build_deb 1.0.0; build_deb 2.0.0; build_deb 3.0.0
        ls -l /tmp/*.deb"
    # `dpkg -D2` logs every maintainer script it invokes, so the deb half of
    # the ordering claim lands in the transcript instead of being inferred.
    # Output is captured to a file rather than piped so a dpkg failure is
    # never swallowed by the grep.
    local upgrade='dpkg -D2 -i /tmp/arcane-uplink_@V@_all.deb >/tmp/dpkg.log 2>&1 || { cat /tmp/dpkg.log; exit 1; }
        grep -iE "(fork/exec|running).*(preinst|prerm|postinst|postrm)" /tmp/dpkg.log | sed "s/^/  ..   dpkg: /" || true'
    run_upgrade_contract "$name" \
        "dpkg -i /tmp/arcane-uplink_1.0.0_all.deb >/dev/null" \
        "${upgrade//@V@/2.0.0}" \
        "${upgrade//@V@/3.0.0}" \
        "dpkg --purge arcane-uplink >/dev/null" \
        "dpkg -i /tmp/arcane-uplink_2.0.0_all.deb" /tmp/dpkg.log
    docker rm -f "$name" >/dev/null
    echo "=== deb: PASS ==="
}

test_rpm() {
    local name="arcane-uplink-13-3-scriptlet-rpm"
    echo "=== rpm ($RPM_IMAGE) ==="
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker_systemd_start "$name" "$RPM_IMAGE" "$RPM_BOOTSTRAP"
    cexec "$name" "dnf install -y -q rpm-build sudo acl >/tmp/dnf.log 2>&1 || { cat /tmp/dnf.log; exit 1; }
        $STUBS$RPM_BUILD
        # rpmbuild warns about a missing %%changelog on every build; keep the
        # log and only surface it on a real failure.
        { build_rpm 1.0.0; build_rpm 2.0.0; build_rpm 3.0.0; } >/tmp/rpmbuild.log 2>&1 || { cat /tmp/rpmbuild.log; exit 1; }
        ls -l /tmp/*.rpm"
    CHECK_SUDOERS=1
    # `rpm -Uvv` prints "running %post/%preun/%postun scriptlet" in
    # execution order - direct evidence for the ordering claim.
    local upgrade='rpm -Uvv --nosignature /tmp/arcane-uplink-@V@.rpm >/tmp/rpm.log 2>&1 || { cat /tmp/rpm.log; exit 1; }
        grep -oE "%(post|preun|postun)\(arcane-uplink-[0-9.]+-[^)]*\)" /tmp/rpm.log | uniq | sed "s/^/  ..   rpm ran: /" || true'
    run_upgrade_contract "$name" \
        "rpm -U --nosignature /tmp/arcane-uplink-1.0.0.rpm >/dev/null 2>&1" \
        "${upgrade//@V@/2.0.0}" \
        "${upgrade//@V@/3.0.0}" \
        "rpm -e arcane-uplink" \
        "rpm -U --oldpackage --nosignature /tmp/arcane-uplink-2.0.0.rpm" /tmp/rpm.log
    run_sudoers_contract "$name"
    docker rm -f "$name" >/dev/null
    echo "=== rpm: PASS ==="
}

assert_bundler_wiring

case "${1:-both}" in
    deb) test_deb ;;
    rpm) test_rpm ;;
    both) test_deb; test_rpm ;;
    *) echo "usage: $0 [deb|rpm|both]" >&2; exit 2 ;;
esac

echo "=== scriptlet-upgrade-test: PASS ==="
