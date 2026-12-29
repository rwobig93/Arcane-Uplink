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

install -Dm755 "$script_dir/uplink-agent" "$prefix/bin/uplink-agent"
install -Dm644 "$script_dir/arcane-uplink-agent.service" \
    /etc/systemd/system/arcane-uplink-agent.service
install -Dm644 "$script_dir/arcane-uplink-act.socket" \
    /etc/systemd/system/arcane-uplink-act.socket
install -Dm644 "$script_dir/arcane-uplink-act@.service" \
    "/etc/systemd/system/arcane-uplink-act@.service"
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

systemctl daemon-reload
systemctl enable arcane-uplink-agent.service
# The root action helper's socket (privileged entity actions); only the
# agent account can connect to it.
systemctl enable --now arcane-uplink-act.socket

echo ""
echo "Arcane Uplink agent installed and enabled (not started)."
echo "Add yourself to the 'arcane-uplink' group, then log out/in (or reboot):"
echo ""
echo "    sudo usermod -aG arcane-uplink $USER"
echo ""
echo "Then start the agent:"
echo ""
echo "    sudo systemctl start arcane-uplink-agent.service"
echo ""
