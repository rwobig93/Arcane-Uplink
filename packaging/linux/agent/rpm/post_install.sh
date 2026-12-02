#!/bin/sh
# RPM %post scriptlet (packaging: item 4-2). cargo-generate-rpm
# (post_install_script in crates/uplink-app/Cargo.toml) embeds this file's
# contents directly into the package header's %post scriptlet - rpm never
# ships it as a separate on-disk file the way dpkg does with maintainer
# scripts, so unlike the Debian scripts this cannot source a shared library
# from the package itself; keep it self-contained (mirrors, rather than
# reuses, agent/scripts/common.sh).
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
    # First install only: an upgrade keeps the administrator's enablement.
    if [ "${1:-1}" -eq 1 ]; then
        systemctl enable "$UNIT_NAME" || true
    fi
fi

# NOTE: the upgrade restart is deliberately NOT here. On an rpm upgrade the
# scriptlet order is
#     new %pre -> unpack new files -> new %post -> old %preun -> old %postun
# so a `systemctl try-restart` in this file would be undone by whatever the
# old package's %preun does next. It lives in the old package's %postun
# (post_remove.sh), the last scriptlet to run - matching
# %systemd_postun_with_restart's `if [ $1 -ge 1 ]` placement in systemd's
# macros.systemd.in (item 13-3).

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
