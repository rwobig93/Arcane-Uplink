#!/usr/bin/env bash
# Desktop session for the app upgrade checks (lib/app-upgrade.sh): runs INSIDE
# the test container as the signed-in user, never on the host. It is the
# headless stack of scripts/ci/linux-runtime/run.sh (Xvfb, fake_desktop.py,
# software renderer) around the INSTALLED /usr/bin/uplink-ui.
#
#   run app|desktop  start the display and fake desktop, plus the app for
#                    `app`, then stay until the container goes away. Needs a
#                    session bus: dbus-run-session or the systemd user bus.
#   refresh          have the fake desktop re-read the tray menu now
set -euo pipefail

FAKE_DESKTOP=/workspace/scripts/ci/linux-runtime/fake_desktop.py
WORK=/tmp/uplink-app
DISPLAY_NUM=99

die() { echo "app-session.sh: $*" >&2; exit 1; }

wait_for() {
    local deadline=$(( SECONDS + 60 ))
    until "$@" 2>/dev/null; do
        (( SECONDS < deadline )) || return 1
        sleep 0.5
    done
}

run_session() {
    local what="$1"
    mkdir -p "$WORK/run"
    chmod 700 "$WORK/run"
    exec >"$WORK/session.log" 2>&1

    HOME="$(getent passwd "$(id -u)" | cut -d: -f6)"
    export HOME
    export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
    export XDG_STATE_HOME="$HOME/.local/state"
    # A systemd user session brings its own runtime directory.
    export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-$WORK/run}"
    export XDG_CURRENT_DESKTOP=fake DISPLAY=":$DISPLAY_NUM"
    # No GPU in the container.
    export ICED_BACKEND=tiny-skia
    [[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]] || die "no session bus"
    printf '%s\n' "$DBUS_SESSION_BUS_ADDRESS" >"$WORK/bus"

    Xvfb ":$DISPLAY_NUM" -screen 0 1280x800x24 >"$WORK/xvfb.log" 2>&1 &
    wait_for test -S "/tmp/.X11-unix/X$DISPLAY_NUM" || die "Xvfb did not start"
    python3 "$FAKE_DESKTOP" serve --out "$WORK/desktop.json" >"$WORK/fake-desktop.log" 2>&1 &
    wait_for grep -q ready "$WORK/fake-desktop.log" || die "fake desktop did not start"
    if [[ "$what" == app ]]; then
        /usr/bin/uplink-ui >"$WORK/app.log" 2>&1 &
    fi
    touch "$WORK/ready"
    # Outlives the app: dbus-run-session ends the bus, and with it the
    # restarted app, as soon as this script exits.
    exec sleep infinity
}

case "${1:-}" in
    run) run_session "${2:-app}" ;;
    refresh)
        DBUS_SESSION_BUS_ADDRESS="$(cat "$WORK/bus")"
        export DBUS_SESSION_BUS_ADDRESS
        exec python3 "$FAKE_DESKTOP" refresh
        ;;
    *) die "usage: $0 run app|desktop | refresh" ;;
esac
