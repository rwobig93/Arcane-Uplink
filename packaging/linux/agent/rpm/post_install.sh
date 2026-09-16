#!/bin/sh
# RPM %post scriptlet (packaging: item 4-2). Tauri's rpm bundler
# (bundle.linux.rpm.postInstallScript) embeds this file's contents directly
# into the generated spec's %post section - rpm never ships it as a
# separate on-disk file the way dpkg does with maintainer scripts, so unlike
# the Debian scripts this cannot source a shared library from the package
# itself; keep it self-contained (mirrors, rather than reuses,
# agent/scripts/common.sh).
#
# $1: 1 on a fresh install, 2+ on an upgrade (this is the *new* package's
# %post, run after its files are in place) - see rpm(8) "Triggers".
set -e

UNIT_NAME="arcane-uplink-agent.service"
SYSUSERS_CONF="/usr/lib/sysusers.d/arcane-uplink.conf"
TMPFILES_CONF="/usr/lib/tmpfiles.d/arcane-uplink.conf"

if command -v systemd-sysusers >/dev/null 2>&1; then
    systemd-sysusers "$SYSUSERS_CONF"
else
    getent group arcane-uplink >/dev/null 2>&1 || groupadd --system arcane-uplink
    getent passwd arcane-uplink >/dev/null 2>&1 || useradd --system \
        --gid arcane-uplink \
        --home-dir /var/lib/arcane-uplink \
        --no-create-home \
        --shell /usr/sbin/nologin \
        --comment "Arcane Uplink privileged agent" \
        arcane-uplink
fi

if command -v systemd-tmpfiles >/dev/null 2>&1; then
    systemd-tmpfiles --create "$TMPFILES_CONF"
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
    systemctl enable "$UNIT_NAME" || true
fi

invoking_user="${SUDO_USER:-}"
if [ -z "$invoking_user" ]; then
    invoking_user="$(logname 2>/dev/null || true)"
fi
if [ -z "$invoking_user" ] || [ "$invoking_user" = "root" ]; then
    invoking_user="<your-username>"
fi
echo ""
echo "Arcane Uplink: to use the UI without degraded mode, add your user to"
echo "the 'arcane-uplink' group and log out/in (or reboot) for it to take effect:"
echo ""
echo "    sudo usermod -aG arcane-uplink $invoking_user"
echo ""

exit 0
