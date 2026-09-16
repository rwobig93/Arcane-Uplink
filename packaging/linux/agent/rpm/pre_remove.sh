#!/bin/sh
# RPM %preun scriptlet (packaging: item 4-2). See post_install.sh's header
# for why this duplicates rather than sources agent/scripts/common.sh.
#
# $1: 0 on final removal (uninstall, or `dnf remove`), 1+ on an upgrade
# (this is the *old* package's %preun, run before the new version's files
# replace it) - see rpm(8) "Triggers".
set -e

UNIT_NAME="arcane-uplink-agent.service"

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    systemctl stop "$UNIT_NAME" >/dev/null 2>&1 || true
    if [ "$1" = "0" ]; then
        systemctl disable "$UNIT_NAME" >/dev/null 2>&1 || true
    fi
fi

exit 0
