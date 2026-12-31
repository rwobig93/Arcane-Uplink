#!/usr/bin/env bash
# Proves the update path of the tarball's install.sh against a real systemd:
#
#   running agent            -> restarted onto the new binary and checked
#   stopped agent            -> stays stopped
#   disabled agent           -> stays disabled, running or not
#   new version not running  -> install.sh fails
#
# Needs no build output: the agent is a small compiled stand-in (install.sh
# asks the running process for its version, which a shell script cannot
# answer) next to the real units and configuration files.
#
# Prerequisites: docker.
# Usage: packaging/linux/tarball-upgrade-test.sh
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
cd "$SCRIPT_DIR/../.."

ARCANE_REPO_ROOT="$(arcane_repo_root)"
UNIT="arcane-uplink-agent.service"
IMAGE="${ARCANE_DEB_IMAGE:-debian:13}"
NAME="arcane-uplink-tarball-upgrade"
BOOTSTRAP='export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus gcc libc6-dev >/dev/null'

ok() { echo "  ok   - $*"; }
fail() { echo "  FAIL - $*" >&2; exit 1; }
cexec() { docker exec "$NAME" bash -euo pipefail -c "$1"; }
assert_state() { docker_systemd_assert_state "$NAME" "$UNIT" "$1" "$2"; }
main_pid() { docker exec "$NAME" systemctl show -p MainPID --value "$UNIT" | tr -d '\r'; }
assert_disabled() {
    if docker exec "$NAME" systemctl is-enabled "$UNIT" >/dev/null 2>&1; then
        fail "$1: the unit was enabled again"
    fi
    ok "$1: the unit stays disabled"
}
# run_install <version> [exit code of the service instead of running]
run_install() { cexec "stage $*; cd /opt/stage && ./install.sh"; }

SETUP='
cat > /usr/local/bin/stage <<"STAGE"
#!/bin/sh
set -e
S=/workspace/packaging/linux
rm -rf /opt/stage && mkdir -p /opt/stage/sysusers.d /opt/stage/tmpfiles.d
cp $S/tarball/install.sh /opt/stage/
cat > /opt/stage/agent.c <<C
#include <stdio.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    if (argc > 1 && !strcmp(argv[1], "version")) { puts("$1"); return 0; }
    if (${2:-0}) return ${2:-0};
    for (;;) pause();
}
C
gcc -o /opt/stage/uplink-agent /opt/stage/agent.c
D=/workspace/crates/uplink-agent/dist/linux
# Type=notify and the watchdog need the real agent.
sed -e "s#^Type=notify\$#Type=exec#" -e "s#^WatchdogSec=.*##" \
    $D/arcane-uplink-agent.service > /opt/stage/arcane-uplink-agent.service
cp $D/arcane-uplink-act.socket "$D/arcane-uplink-act@.service" $D/arcane-uplink-smart.socket \
    "$D/arcane-uplink-smart@.service" $D/arcane-uplink-disk-setup.service $D/dev.arcaneuplink.policy \
    $D/50-arcane-uplink.rules $D/dev.arcaneuplink.pkla /opt/stage/
cp $S/agent/sysusers.d/arcane-uplink.conf /opt/stage/sysusers.d/
cp $S/agent/tmpfiles.d/arcane-uplink.conf $S/agent/tmpfiles.d/arcane-uplink-sudoers.conf \
    /opt/stage/tmpfiles.d/
: > /opt/stage/uplink-ebpf.bpf.o
chmod 755 /opt/stage/install.sh
STAGE
chmod 755 /usr/local/bin/stage
'

trap 'docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
docker_systemd_start "$NAME" "$IMAGE" "$BOOTSTRAP"
cexec "$SETUP"

echo "--- fresh install enables, does not start ---"
run_install 1.0.0
assert_state inactive "fresh install"
docker exec "$NAME" systemctl is-enabled "$UNIT" >/dev/null || fail "fresh install did not enable the unit"

echo "--- running agent is restarted onto the new version ---"
docker exec "$NAME" systemctl start "$UNIT"
before="$(main_pid)"
out="$(run_install 2.0.0)"
echo "$out"
assert_state active "update of a running agent"
[[ "$(main_pid)" != "$before" ]] || fail "not restarted"
[[ "$(cexec "/proc/$(main_pid)/exe version")" == 2.0.0 ]] || fail "old version still running"
grep -q "version 2.0.0 is running" <<<"$out" || fail "the running version was not reported"
ok "restarted onto 2.0.0"

echo "--- running but disabled: restarted, stays disabled ---"
docker exec "$NAME" systemctl disable "$UNIT" >/dev/null 2>&1
run_install 3.0.0 >/dev/null
assert_state active "update of a running, disabled agent"
[[ "$(cexec "/proc/$(main_pid)/exe version")" == 3.0.0 ]] || fail "old version still running"
assert_disabled "running"

echo "--- stopped and disabled: stays so ---"
docker exec "$NAME" systemctl stop "$UNIT"
run_install 4.0.0 >/dev/null
assert_state inactive "update of a stopped agent"
assert_disabled "stopped"

echo "--- an old binary that stays in use is reported ---"
docker exec "$NAME" systemctl start "$UNIT"
cexec "cp /usr/local/bin/uplink-agent /usr/local/bin/uplink-agent.kept
    mkdir -p /etc/systemd/system/$UNIT.d
    printf '[Service]\nExecStart=\nExecStart=/usr/local/bin/uplink-agent.kept service\n' >/etc/systemd/system/$UNIT.d/kept.conf
    systemctl daemon-reload && systemctl restart $UNIT"
if run_install 5.0.0 >/dev/null 2>&1; then
    fail "install.sh reported success while 4.0.0 was running"
fi
ok "install.sh fails"
cexec "rm -r /etc/systemd/system/$UNIT.d && systemctl daemon-reload && systemctl restart $UNIT"

echo "--- a new version that does not start is reported ---"
if run_install 6.0.0 1 >/dev/null 2>&1; then
    fail "install.sh reported success for an agent that exits at once"
fi
ok "install.sh fails"

echo "=== tarball-upgrade-test: PASS ==="
