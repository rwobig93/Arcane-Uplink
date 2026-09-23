#!/bin/sh
# RPM %preun scriptlet (packaging: item 4-2). See post_install.sh's header
# for why this duplicates rather than sources agent/scripts/common.sh.
#
# $1: 0 on final removal (uninstall, or `dnf remove`), 1+ on an upgrade
# (this is the *old* package's %preun, run before the new version's files
# replace it) - see rpm(8) "Triggers".
#
# Scriptlet order on an rpm upgrade is:
#     new %pre -> unpack new files -> new %post -> old %preun -> remove
#     orphaned old files -> old %postun
# so this scriptlet runs AFTER the new package's %post. Anything it stops
# here can no longer be restarted by %post - which is why the upgrade
# restart lives in the old package's %postun (post_remove.sh), the last
# scriptlet in the transaction (item 13-3).
set -e

UNIT_NAME="arcane-uplink-agent.service"

# Stop/disable ONLY on a real uninstall, mirroring %systemd_preun's
# `if [ $1 -eq 0 ]` guard (systemd's macros.systemd.in). On an upgrade this
# is deliberately a no-op: leaving the unit in whatever state the admin put
# it in is what lets %postun's try-restart tell "was running" from "was
# deliberately stopped".
if [ "$1" = "0" ]; then
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl stop "$UNIT_NAME" >/dev/null 2>&1 || true
        systemctl disable "$UNIT_NAME" >/dev/null 2>&1 || true
    fi
fi

exit 0
