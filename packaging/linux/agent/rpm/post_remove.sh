#!/bin/sh
# RPM %postun scriptlet. See post_install.sh's header
# for why this duplicates rather than sources agent/scripts/common.sh.
#
# $1: 0 on final removal (uninstall) - the state/log/run directories are removed
# here, since rpm (unlike dpkg) has no separate remove-vs-purge distinction:
# a plain `dnf remove`/`rpm -e` IS the final word on this package's data.
# $1: 1+ on an upgrade (this is the *old* package's %postun, run after the
# new version's files have already replaced it).
#
# This is the LAST scriptlet of an rpm upgrade transaction:
#     new %pre -> unpack new files -> new %post -> old %preun ->
#     remove orphaned old files -> old %postun
# which is why the upgrade restart belongs here and not in %post - see
# pre_remove.sh/post_install.sh.
set -e

UNIT_NAME="arcane-uplink-agent.service"

if [ "$1" = "0" ]; then
    rm -rf /var/lib/arcane-uplink
    rm -rf /var/log/arcane-uplink
    # Left behind by the unit's RuntimeDirectoryPreserve= when %preun stopped
    # the service.
    rm -rf /run/arcane-uplink

    # Takes back the read access of arcane-uplink-sudoers.conf.
    if command -v setfacl >/dev/null 2>&1 && [ -d /etc/sudoers.d ]; then
        setfacl -x u:arcane-uplink /etc/sudoers.d >/dev/null 2>&1 || true
        # -x leaves the list's mask behind. -b removes that too, but with every
        # other entry, so only when the administrator has none.
        if acl="$(getfacl -cp /etc/sudoers.d 2>/dev/null)" &&
            ! printf '%s\n' "$acl" | grep -qE '^(default:|(user|group):[^:]+:)'; then
            setfacl -b /etc/sudoers.d >/dev/null 2>&1 || true
        fi
    fi
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    # Must precede the try-restart below so systemd is already holding the
    # NEW version's unit file when it restarts the service.
    systemctl daemon-reload || true

    if [ "$1" -ge 1 ]; then
        # Upgrade, not uninstall - the same guard %systemd_postun_with_restart
        # uses (systemd's macros.systemd.in). try-restart restarts the unit
        # only if it is still running, and the old %preun deliberately left
        # it alone on upgrade, so:
        #   running before the upgrade -> restarted onto the new binary,
        #   deliberately stopped       -> stays stopped.
        # A fresh install never reaches this scriptlet at all (there is no
        # old package to run %postun), so the "admins control the first
        # start" behaviour in post_install.sh is untouched.
        systemctl try-restart "$UNIT_NAME" >/dev/null 2>&1 || true
    fi
fi

exit 0
