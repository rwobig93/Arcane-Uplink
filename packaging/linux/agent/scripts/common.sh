#!/bin/sh
# Shared helpers for the Debian postinst/prerm maintainer scripts
# (packaging: item 4-2). Installed to
# /usr/lib/arcane-uplink/packaging-common.sh by the deb package's `files`
# mapping and sourced with an absolute path.
#
# NOT sourced by postrm: dpkg removes a package's shipped files *before*
# running postrm (except conffiles), so by the time postrm runs on `purge`
# this file is already gone. postrm is therefore kept small and
# self-contained instead - see debian/postrm.
#
# NOT used by the RPM scriptlets either: rpm embeds %post/%preun/%postun
# script bodies directly into the package's own metadata rather than
# shipping them as separate files, so there is nothing to source from - see
# rpm/post_install.sh, rpm/pre_remove.sh, rpm/post_remove.sh, which
# duplicate the small amount of logic below instead.
#
# POSIX sh (not bash): maintainer scripts must run under /bin/sh (dash on
# Debian, typically dash-compatible ash/busybox on some distros).
set -e

UNIT_NAME="arcane-uplink-agent.service"
SYSUSERS_CONF="/usr/lib/sysusers.d/arcane-uplink.conf"
TMPFILES_CONF="/usr/lib/tmpfiles.d/arcane-uplink.conf"

# Creates the `arcane-uplink` system user/group (idempotent - systemd-sysusers
# no-ops if they already exist) and the runtime/state/log directories as a
# fallback for init systems that ignore the unit's own
# RuntimeDirectory=/StateDirectory=/LogsDirectory= directives.
arcane_uplink_provision_system_identity() {
    if command -v systemd-sysusers >/dev/null 2>&1; then
        systemd-sysusers "$SYSUSERS_CONF"
    else
        # systemd-sysusers is normally present wherever systemd itself is
        # (a hard prerequisite of this package - see debian/control
        # Depends), but fall back to plain useradd/groupadd for minimal
        # container-style base images that strip it out.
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
}

# Decides whether this run may `systemctl enable` the unit. Only a first
# install enables it; an upgrade keeps whatever enablement the administrator
# left, so a deliberate `systemctl disable` survives package upgrades.
# $1: "install" or "upgrade". The rpm %post mirrors this check inline (it
# cannot source this file) using `[ "$1" -eq 1 ]`.
uplink_should_enable() {
    [ "${1:-}" = "install" ]
}

# Reloads unit files and, on a first install only, enables (but does not
# start) the service, so admins control the first start explicitly (e.g.
# after confirming group membership below).
# $1: "install" or "upgrade" (see uplink_should_enable).
arcane_uplink_enable_service() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl daemon-reload || true
        if uplink_should_enable "${1:-upgrade}"; then
            systemctl enable "$UNIT_NAME" || true
        fi
    fi
}

# Restarts the service only if it is currently active, and is a no-op
# otherwise (systemctl(1) try-restart: "restart ... if [the units] are
# running. This does nothing if units are not running").
#
# This is the whole upgrade contract, and it only holds because prerm no
# longer stops the unit on `upgrade` (see debian/prerm - the
# dh_installsystemd compat-10+ "restart after upgrade" idiom): by the time
# the new version's `postinst configure` runs, the unit is still in whatever
# state the admin left it in, so
#   - running before the upgrade  -> restarted onto the new binary/unit,
#   - deliberately stopped        -> stays stopped,
#   - fresh install (never run)   -> stays stopped, preserving the
#     "admins control the first start" choice in
#     arcane_uplink_enable_service above.
#
# Note this is deliberately *not* dh_installsystemd's generated
# `start`-on-install / `restart`-on-upgrade split: that would start the unit
# on a fresh install, which this package must not do. `try-restart` alone
# gives the correct behaviour in all three cases, so postinst calls it
# unconditionally on `configure` rather than gating on "$2".
arcane_uplink_try_restart_service() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl try-restart "$UNIT_NAME" >/dev/null 2>&1 || true
    fi
}

# Stops (and, on permanent removal, disables) the service. Safe to call even
# if the service was never started.
#
# Only ever called for a *permanent* removal (prerm remove). It must not be
# called on `upgrade`: stopping there destroys the information
# arcane_uplink_try_restart_service needs, leaving a previously-running
# agent down after the upgrade.
arcane_uplink_stop_service() {
    disable="${1:-0}"
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl stop "$UNIT_NAME" >/dev/null 2>&1 || true
        if [ "$disable" = "1" ]; then
            systemctl disable "$UNIT_NAME" >/dev/null 2>&1 || true
        fi
    fi
}

# Prints (never auto-runs, since group changes need a re-login to take
# effect and postinst may run unattended/non-interactively) the command the
# invoking human needs to run to use the UI without falling back to degraded
# mode. Best-effort guess at "the invoking human": SUDO_USER when the
# package was installed via `sudo apt install`/`sudo dpkg -i`, falling back
# to `logname`, falling back to a generic placeholder.
arcane_uplink_print_group_hint() {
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
}
