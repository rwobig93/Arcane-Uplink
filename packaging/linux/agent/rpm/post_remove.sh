#!/bin/sh
# RPM %postun scriptlet (packaging: item 4-2). See post_install.sh's header
# for why this duplicates rather than sources agent/scripts/common.sh.
#
# $1: 0 on final removal (uninstall) - the state/log directories are removed
# here, since rpm (unlike dpkg) has no separate remove-vs-purge distinction:
# a plain `dnf remove`/`rpm -e` IS the final word on this package's data.
# $1: 1+ on an upgrade (this is the *old* package's %postun, run after the
# new version's files have already replaced it) - do nothing, the new
# version owns the directories now.
set -e

if [ "$1" = "0" ]; then
    rm -rf /var/lib/arcane-uplink
    rm -rf /var/log/arcane-uplink
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
fi

exit 0
