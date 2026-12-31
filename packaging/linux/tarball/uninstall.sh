#!/bin/sh
# Standalone arcane-uplink-agent uninstaller, the
# counterpart to install.sh for tarball (non-deb/rpm) installs. Run as root.
# Usage: sudo ./uninstall.sh [--purge]
#   --purge also removes /var/lib/arcane-uplink and /var/log/arcane-uplink
#   (see debian/postrm's comment on why the arcane-uplink system user/group
#   itself is left in place either way).
set -e

if [ "$(id -u)" -ne 0 ]; then
    echo "uninstall.sh: must be run as root (try: sudo ./uninstall.sh)" >&2
    exit 1
fi

prefix="${PREFIX:-/usr/local}"

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    for helper in arcane-uplink-act arcane-uplink-smart; do
        systemctl stop "$helper.socket" >/dev/null 2>&1 || true
        systemctl stop "$helper@*.service" >/dev/null 2>&1 || true
        systemctl disable "$helper.socket" >/dev/null 2>&1 || true
    done
    systemctl stop arcane-uplink-agent.service >/dev/null 2>&1 || true
    systemctl disable arcane-uplink-agent.service >/dev/null 2>&1 || true
fi

rm -f /etc/systemd/system/arcane-uplink-agent.service
rm -f /etc/systemd/system/arcane-uplink-act.socket
rm -f "/etc/systemd/system/arcane-uplink-act@.service"
rm -f /etc/systemd/system/arcane-uplink-smart.socket
rm -f "/etc/systemd/system/arcane-uplink-smart@.service"
rm -f /etc/systemd/system/arcane-uplink-disk-setup.service
rm -f /usr/lib/sysusers.d/arcane-uplink.conf
rm -f /usr/lib/tmpfiles.d/arcane-uplink.conf
# The read access to /etc/sudoers.d, where install.sh added it.
if [ -e /usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf ]; then
    if command -v setfacl >/dev/null 2>&1 && [ -d /etc/sudoers.d ]; then
        setfacl -x u:arcane-uplink /etc/sudoers.d >/dev/null 2>&1 || true
        # -x leaves the list's mask behind. -b removes that too, but with every
        # other entry, so only when the administrator has none.
        if acl="$(getfacl -cp /etc/sudoers.d 2>/dev/null)" &&
            ! printf '%s\n' "$acl" | grep -qE '^(default:|(user|group):[^:]+:)'; then
            setfacl -b /etc/sudoers.d >/dev/null 2>&1 || true
        fi
    fi
    rm -f /usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf
fi
rm -f /usr/share/polkit-1/actions/dev.arcaneuplink.policy
rm -f /usr/share/polkit-1/rules.d/50-arcane-uplink.rules
rm -f /var/lib/polkit-1/localauthority/10-vendor.d/dev.arcaneuplink.pkla
rm -f "$prefix/bin/uplink-agent"
rm -f /usr/lib/arcane-uplink/uplink-ebpf.bpf.o
rmdir /usr/lib/arcane-uplink 2>/dev/null || true

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
fi

# Left behind by the unit's RuntimeDirectoryPreserve= when the service stopped.
rm -rf /run/arcane-uplink

if [ "${1:-}" = "--purge" ]; then
    rm -rf /var/lib/arcane-uplink
    rm -rf /var/log/arcane-uplink
fi

echo "Arcane Uplink agent uninstalled."
