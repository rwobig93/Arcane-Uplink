#!/bin/sh
# Standalone arcane-uplink-agent installer, for
# AppImage users who want full (non-degraded-mode) functionality without
# installing a .deb/.rpm. Bundled inside
# arcane-uplink-agent-<version>-linux-x86_64.tar.gz alongside this script -
# see build-agent-tarball.sh for how the tarball is assembled and
# packaging/linux/appimage/AGENT-README.md for the user-facing instructions
# that point here.
#
# Run as root (sudo ./install.sh) from the extracted tarball's directory.
set -e

if [ "$(id -u)" -ne 0 ]; then
    echo "install.sh: must be run as root (try: sudo ./install.sh)" >&2
    exit 1
fi

script_dir="$(cd "$(dirname "$0")" && pwd)"
# Before anything is installed: the binary does not start on an older glibc.
if ! "$script_dir/uplink-agent" version >/dev/null; then
    echo "install.sh: uplink-agent cannot run on this system (it needs glibc 2.39 or newer); nothing was installed" >&2
    exit 1
fi
prefix="${PREFIX:-/usr/local}"
unit=arcane-uplink-agent.service

# What is there before anything is replaced: an update keeps a stopped or
# disabled agent that way.
upgrade=0
running=0
if [ -e "/etc/systemd/system/$unit" ]; then
    upgrade=1
    case "$(systemctl is-active "$unit" 2>/dev/null || true)" in
        active | activating | reloading) running=1 ;;
    esac
fi

install -Dm755 "$script_dir/uplink-agent" "$prefix/bin/uplink-agent"
install -Dm644 "$script_dir/arcane-uplink-agent.service" \
    /etc/systemd/system/arcane-uplink-agent.service
install -Dm644 "$script_dir/arcane-uplink-act.socket" \
    /etc/systemd/system/arcane-uplink-act.socket
install -Dm644 "$script_dir/arcane-uplink-act@.service" \
    "/etc/systemd/system/arcane-uplink-act@.service"
install -Dm644 "$script_dir/arcane-uplink-smart.socket" \
    /etc/systemd/system/arcane-uplink-smart.socket
install -Dm644 "$script_dir/arcane-uplink-smart@.service" \
    "/etc/systemd/system/arcane-uplink-smart@.service"
install -Dm644 "$script_dir/arcane-uplink-disk-setup.service" \
    /etc/systemd/system/arcane-uplink-disk-setup.service
install -Dm644 "$script_dir/sysusers.d/arcane-uplink.conf" \
    /usr/lib/sysusers.d/arcane-uplink.conf
install -Dm644 "$script_dir/tmpfiles.d/arcane-uplink.conf" \
    /usr/lib/tmpfiles.d/arcane-uplink.conf
install -Dm644 "$script_dir/dev.arcaneuplink.policy" \
    /usr/share/polkit-1/actions/dev.arcaneuplink.policy
install -Dm644 "$script_dir/50-arcane-uplink.rules" \
    /usr/share/polkit-1/rules.d/50-arcane-uplink.rules
install -Dm644 "$script_dir/dev.arcaneuplink.pkla" \
    /var/lib/polkit-1/localauthority/10-vendor.d/dev.arcaneuplink.pkla
install -Dm644 "$script_dir/uplink-ebpf.bpf.o" \
    /usr/lib/arcane-uplink/uplink-ebpf.bpf.o

# The tarball's unit uses an absolute ExecStart of /usr/bin/uplink-agent so
# it matches the deb/rpm-installed layout exactly; if PREFIX differs from
# /usr (default /usr/local above), rewrite ExecStart to match where the
# binary actually landed.
if [ "$prefix" != "/usr" ]; then
    sed -i "s#^ExecStart=.*#ExecStart=$prefix/bin/uplink-agent service#" \
        /etc/systemd/system/arcane-uplink-agent.service
    sed -i "s#^ExecStart=.*#ExecStart=$prefix/bin/uplink-agent act-helper#" \
        "/etc/systemd/system/arcane-uplink-act@.service"
    sed -i "s#^ExecStart=.*#ExecStart=$prefix/bin/uplink-agent smart-helper#" \
        "/etc/systemd/system/arcane-uplink-smart@.service"
    sed -i "s#^ExecStart=.*#ExecStart=$prefix/bin/uplink-agent disk-setup-helper#" \
        /etc/systemd/system/arcane-uplink-disk-setup.service
fi

if command -v systemd-sysusers >/dev/null 2>&1; then
    systemd-sysusers /usr/lib/sysusers.d/arcane-uplink.conf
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
    systemd-tmpfiles --create /usr/lib/tmpfiles.d/arcane-uplink.conf
fi

# Read access to /etc/sudoers.d, only where the agent account lacks it (the
# folder is 0750 on Fedora and RHEL). An installed file is applied again, so an
# update keeps it current.
sudoers_conf=/usr/lib/tmpfiles.d/arcane-uplink-sudoers.conf
if command -v systemd-tmpfiles >/dev/null 2>&1 && [ -d /etc/sudoers.d ]; then
    if [ -e "$sudoers_conf" ] ||
        ! runuser -u arcane-uplink -- sh -c 'test -r /etc/sudoers.d && test -x /etc/sudoers.d' 2>/dev/null; then
        install -Dm644 "$script_dir/tmpfiles.d/arcane-uplink-sudoers.conf" "$sudoers_conf"
        # A bare name, so that a file of this name in /etc/tmpfiles.d/ replaces it.
        systemd-tmpfiles --create arcane-uplink-sudoers.conf ||
            echo "install.sh: warning: could not give the agent read access to /etc/sudoers.d; changes there are not reported" >&2
    fi
fi

systemctl daemon-reload
if [ "$upgrade" -eq 0 ]; then
    systemctl enable "$unit"
fi
# The sockets of the root helpers (privileged entity actions, disk health);
# only the agent account can connect to them. A masked socket is the
# administrator's choice and must not end the script.
for socket in arcane-uplink-act.socket arcane-uplink-smart.socket; do
    case "$(systemctl is-enabled "$socket" 2>/dev/null || true)" in
        masked*) ;;
        *) systemctl enable --now "$socket" ;;
    esac
done

if [ "$upgrade" -eq 1 ]; then
    version="$("$prefix/bin/uplink-agent" version)"
    echo ""
    if [ "$running" -eq 0 ]; then
        echo "Arcane Uplink agent updated to $version. It was not running, so it was not started."
        exit 0
    fi
    # Asks the running process itself, so an old binary still in use or one a
    # drop-in starts from elsewhere does not pass.
    now=""
    if systemctl try-restart "$unit" && systemctl is-active --quiet "$unit"; then
        pid="$(systemctl show -p MainPID --value "$unit")"
        now="$("/proc/$pid/exe" version 2>/dev/null || true)"
    fi
    if [ "$now" != "$version" ]; then
        echo "install.sh: version $version is installed but not running; see 'systemctl status $unit'" >&2
        exit 1
    fi
    echo "Arcane Uplink agent updated and restarted: version $version is running."
    exit 0
fi

echo ""
echo "Arcane Uplink agent installed and enabled (not started)."
echo "Add yourself to the 'arcane-uplink' group, then log out/in (or reboot):"
echo ""
echo "    sudo usermod -aG arcane-uplink ${SUDO_USER:-${USER:-root}}"
echo ""
echo "Then start the agent:"
echo ""
echo "    sudo systemctl start arcane-uplink-agent.service"
echo ""
echo "Disk health needs smartctl from the package smartmontools."
echo ""
