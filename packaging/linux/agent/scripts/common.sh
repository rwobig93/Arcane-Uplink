#!/bin/sh
# Shared helpers for the Debian postinst/prerm maintainer scripts. Installed to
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

# Reloads unit files and, on a first install only, enables and starts the
# service so the UI can connect right away. An upgrade never starts it: the
# restart contract below keeps whatever state the administrator left.
# $1: "install" or "upgrade" (see uplink_should_enable).
arcane_uplink_enable_service() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        systemctl daemon-reload || true
        if uplink_should_enable "${1:-upgrade}"; then
            systemctl enable "$UNIT_NAME" || true
            systemctl start "$UNIT_NAME" || echo "Arcane Uplink: the service did not start; see 'systemctl status $UNIT_NAME'" >&2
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
#   - fresh install              -> already started by
#     arcane_uplink_enable_service, so postinst skips this call on a first
#     install rather than restarting the unit it just started.
#
# This is deliberately *not* dh_installsystemd's generated
# `start`-on-install / `restart`-on-upgrade split: `try-restart` alone gives
# the correct behaviour for an upgrade of a running or stopped unit.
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

HELPERS="arcane-uplink-act arcane-uplink-smart"

# Enables and starts the sockets of the root helpers. Runs on every
# `postinst configure`, install and upgrade alike: a socket is part of the
# agent rather than a service the administrator schedules, and an upgrade
# from a release without it must turn it on. An administrator opts out with
# `systemctl mask`, which this leaves alone (enable and start both fail on a
# masked unit, so it is skipped quietly). `start` is a no-op on an active
# socket, so an upgrade never drops a connection in flight.
arcane_uplink_enable_helper_sockets() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        for helper in $HELPERS; do
            case "$(systemctl is-enabled "$helper.socket" 2>/dev/null || true)" in
                masked*) continue ;;
            esac
            systemctl enable "$helper.socket" >/dev/null 2>&1 || true
            systemctl start "$helper.socket" || echo "Arcane Uplink: a helper socket did not start; see 'systemctl status $helper.socket'" >&2
        done
    fi
}

# Stops and disables the helper sockets and ends helper instances still
# running. Permanent removal only (prerm remove), like
# arcane_uplink_stop_service.
arcane_uplink_stop_helper_sockets() {
    if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        for helper in $HELPERS; do
            systemctl stop "$helper.socket" >/dev/null 2>&1 || true
            systemctl stop "$helper@*.service" >/dev/null 2>&1 || true
            systemctl disable "$helper.socket" >/dev/null 2>&1 || true
        done
    fi
}

# Adds the human who ran the installer to the `arcane-uplink` group so the UI
# can reach the agent socket (0660, group arcane-uplink). The user comes from
# SUDO_USER, or from PKEXEC_UID mapped to a name. Root is never added, and
# nothing happens when neither variable identifies an existing user. Sets
# ARCANE_UPLINK_GROUP_USER to the member (empty when nobody was added). The
# membership applies to new login sessions only.
arcane_uplink_add_invoking_user() {
    ARCANE_UPLINK_GROUP_USER=""
    group_user="${SUDO_USER:-}"
    if [ -z "$group_user" ] && [ -n "${PKEXEC_UID:-}" ]; then
        group_user="$(getent passwd "$PKEXEC_UID" 2>/dev/null | cut -d: -f1)" || group_user=""
        if [ -z "$group_user" ]; then
            group_user="$(id -nu "$PKEXEC_UID" 2>/dev/null)" || group_user=""
        fi
    fi
    if [ -z "$group_user" ] || [ "$group_user" = "root" ]; then
        return 0
    fi
    if ! getent passwd "$group_user" >/dev/null 2>&1; then
        return 0
    fi
    if usermod -aG arcane-uplink "$group_user"; then
        echo "Arcane Uplink: added $group_user to the 'arcane-uplink' group."
        ARCANE_UPLINK_GROUP_USER="$group_user"
    else
        echo "Arcane Uplink: could not add $group_user to the 'arcane-uplink' group." >&2
    fi
}

# Tells the installing human what to do next. Never auto-runs anything: the
# group change needs a new login session and postinst may run unattended.
# Call after arcane_uplink_add_invoking_user.
arcane_uplink_print_group_hint() {
    echo ""
    if [ -n "${ARCANE_UPLINK_GROUP_USER:-}" ]; then
        echo "Arcane Uplink: the service is running. Log out and back in so the"
        echo "'arcane-uplink' group applies to $ARCANE_UPLINK_GROUP_USER, or start the UI now with:"
        echo ""
        echo "    sg arcane-uplink -c uplink-ui"
    else
        echo "Arcane Uplink: to use the UI without limited mode, add your user to"
        echo "the 'arcane-uplink' group and log out/in (or reboot) for it to take effect:"
        echo ""
        echo "    sudo usermod -aG arcane-uplink <your-username>"
    fi
    echo ""
}
