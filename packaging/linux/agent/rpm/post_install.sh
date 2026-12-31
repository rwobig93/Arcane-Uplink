#!/bin/sh
# RPM %post scriptlet. cargo-generate-rpm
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
HELPERS="arcane-uplink-act arcane-uplink-smart"
SYSUSERS_CONF="/usr/lib/sysusers.d/arcane-uplink.conf"
TMPFILES_CONF="/usr/lib/tmpfiles.d/arcane-uplink.conf"
# A bare name, so that a file of this name in /etc/tmpfiles.d/ replaces it.
SUDOERS_CONF="arcane-uplink-sudoers.conf"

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
    # In its own call: without this access the agent only misses changes in
    # /etc/sudoers.d, so a failure must not end the script.
    systemd-tmpfiles --create "$SUDOERS_CONF" || echo "Arcane Uplink: warning: could not give the service read access to /etc/sudoers.d; changes there are not reported." >&2
fi

fresh_install=0
if [ "${1:-1}" -eq 1 ]; then
    fresh_install=1
fi

if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
    systemctl daemon-reload || true
    # First install only: enable and start so the UI can connect right away.
    # An upgrade keeps the administrator's enablement and run state.
    if [ "$fresh_install" -eq 1 ]; then
        systemctl enable "$UNIT_NAME" || true
        systemctl start "$UNIT_NAME" || echo "Arcane Uplink: the service did not start; see 'systemctl status $UNIT_NAME'" >&2
    fi
    # The sockets of the root helpers: install and upgrade alike, unless the
    # administrator masked one. Mirrors arcane_uplink_enable_helper_sockets in
    # agent/scripts/common.sh. Safe here although the old %preun runs next:
    # it stops a socket only when $1 = 0.
    for helper in $HELPERS; do
        case "$(systemctl is-enabled "$helper.socket" 2>/dev/null || true)" in
            masked*) continue ;;
        esac
        systemctl enable "$helper.socket" >/dev/null 2>&1 || true
        systemctl start "$helper.socket" || echo "Arcane Uplink: a helper socket did not start; see 'systemctl status $helper.socket'" >&2
    done
fi

# rpm and dnf allow a downgrade only when asked; this only says what it can
# mean for the database. Both packages are still listed here, and the one with
# the newer transaction id is the one being installed.
if [ "$fresh_install" -eq 0 ]; then
    installed="$(rpm -q --qf '%{INSTALLTID} %{VERSION}\n' arcane-uplink 2>/dev/null | sort -n | cut -d' ' -f2)" || installed=""
    newest="$(echo "$installed" | sort -V | tail -n 1)"
    if [ -n "$installed" ] && [ "$(echo "$installed" | tail -n 1)" != "$newest" ]; then
        echo "Arcane Uplink: warning: this version is older than $newest and may not be able to read the database; the service then does not start." >&2
        if [ -f /var/lib/arcane-uplink/store.db.pre-upgrade ]; then
            echo "Arcane Uplink: a copy of the database from before its last upgrade is at /var/lib/arcane-uplink/store.db.pre-upgrade" >&2
        fi
    fi
fi

# NOTE: the upgrade restart is deliberately NOT here. On an rpm upgrade the
# scriptlet order is
#     new %pre -> unpack new files -> new %post -> old %preun -> old %postun
# so a `systemctl try-restart` in this file would be undone by whatever the
# old package's %preun does next. It lives in the old package's %postun
# (post_remove.sh), the last scriptlet to run - matching
# %systemd_postun_with_restart's `if [ $1 -ge 1 ]` placement in systemd's
# macros.systemd.in.

# First install only: add the installing user (SUDO_USER, or PKEXEC_UID mapped
# to a name) to the arcane-uplink group so the UI can reach the agent socket.
# Root is never added; nothing happens when no user is identified. Mirrors
# arcane_uplink_add_invoking_user in agent/scripts/common.sh.
group_user=""
if [ "$fresh_install" -eq 1 ]; then
    group_user="${SUDO_USER:-}"
    if [ -z "$group_user" ] && [ -n "${PKEXEC_UID:-}" ]; then
        group_user="$(getent passwd "$PKEXEC_UID" 2>/dev/null | cut -d: -f1)" || group_user=""
        if [ -z "$group_user" ]; then
            group_user="$(id -nu "$PKEXEC_UID" 2>/dev/null)" || group_user=""
        fi
    fi
    if [ "$group_user" = "root" ] || { [ -n "$group_user" ] && ! getent passwd "$group_user" >/dev/null 2>&1; }; then
        group_user=""
    fi
    if [ -n "$group_user" ]; then
        if usermod -aG arcane-uplink "$group_user"; then
            echo "Arcane Uplink: added $group_user to the 'arcane-uplink' group."
        else
            echo "Arcane Uplink: could not add $group_user to the 'arcane-uplink' group." >&2
            group_user=""
        fi
    fi
fi

echo ""
if [ -n "$group_user" ]; then
    echo "Arcane Uplink: the service is running. Log out and back in so the"
    echo "'arcane-uplink' group applies to $group_user, or start the UI now with:"
    echo ""
    echo "    sg arcane-uplink -c uplink-ui"
else
    echo "Arcane Uplink: to use the UI without limited mode, add your user to"
    echo "the 'arcane-uplink' group and log out/in (or reboot) for it to take effect:"
    echo ""
    echo "    sudo usermod -aG arcane-uplink <your-username>"
fi
echo ""

exit 0
