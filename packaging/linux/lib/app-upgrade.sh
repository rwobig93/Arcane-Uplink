#!/usr/bin/env bash
# The desktop-app half of cross-version-upgrade.sh: what happens to a running
# uplink-ui when its package is upgraded. Source it from that script only; it
# uses its die/ok/check/cexec/pkg_* helpers, images and package set paths.

APP_USER=uplink-tester
APP_SESSION=/workspace/packaging/linux/lib/app-session.sh
APP_HOME="/home/$APP_USER"
APP_LOG="$APP_HOME/.local/state/arcane-uplink/logs/uplink-ui.log"
APP_CONFIG="$APP_HOME/.config/dev.arcaneuplink.app/ui.json"
APP_WAIT=90
# Longer than the 20s the old app waits for its replacement to take over.
APP_SETTLE=30
# The container of the running app leg, for the exit trap.
APP_CONTAINER=

APP_DEB_TOOLS='DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends xvfb xauth dbus python3-dbus python3-gi fonts-dejavu-core >/dev/null'
APP_RPM_TOOLS='dnf install -y -q xorg-x11-server-Xvfb dbus-daemon python3-dbus python3-gobject-base dejavu-sans-fonts util-linux shadow-utils >/dev/null'
# The autostart leg additionally needs a systemd user session.
APP_USER_SESSION_TOOLS='DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends dbus-user-session libpam-systemd >/dev/null'

app_cleanup() {
    local status=$?
    if [[ -n "$APP_CONTAINER" ]]; then
        if (( status != 0 )); then
            echo "--- logs of $APP_CONTAINER ---" >&2
            docker exec "$APP_CONTAINER" bash -c \
                "tail -n 40 /tmp/uplink-app/*.log $APP_LOG; journalctl --no-pager -n 40 -u arcane-uplink-agent.service; journalctl --no-pager -n 40 _UID=\$(id -u $APP_USER)" >&2 || true
        fi
        docker rm -f "$APP_CONTAINER" >/dev/null 2>&1 || true
        APP_CONTAINER=
    fi
}

# wait_until <command...> - polls until it succeeds or APP_WAIT seconds pass.
wait_until() {
    local deadline=$(( SECONDS + APP_WAIT ))
    until "$@" >/dev/null 2>&1; do
        (( SECONDS < deadline )) || return 1
        sleep 1
    done
}

# Space separated pids of every process running an installed uplink-ui,
# including one whose file an upgrade renamed or removed.
app_pids() {
    docker exec "$1" bash -c 'for p in /proc/[0-9]*; do
        case "$(readlink "$p/exe" 2>/dev/null)" in /usr/bin/uplink-ui*) printf "%s " "${p#/proc/}" ;; esac
    done'
}

# only_app <container> <pid> - that pid is the one app process.
only_app() {
    local pids
    pids="$(app_pids "$1")"
    [[ "$pids" == "$2 " ]]
}

# app_replaced <container> <old pid> <sha256> - exactly one app process, not
# the old one, running the file with that hash.
app_replaced() {
    local pids
    read -r -a pids <<<"$(app_pids "$1")"
    (( ${#pids[@]} == 1 )) && [[ "${pids[0]}" != "$2" ]] && [[ "$(running_sha "$1" "${pids[0]}")" == "$3" ]]
}

app_logged() { docker exec "$1" grep -qF "$2" "$APP_LOG"; }

ui_sha() { cexec "$1" "sha256sum /usr/bin/uplink-ui | cut -d' ' -f1"; }

# The tray menu shows the app's own view of its connection to the service.
app_connected() {
    docker exec "$1" runuser -u "$APP_USER" -- bash "$APP_SESSION" refresh >/dev/null &&
        docker exec "$1" grep -qF '"label": "Service: connected' /tmp/uplink-app/desktop.json
}

# app_machine <container> <image> <bootstrap> <tools> <kind> - a machine with
# package set A installed and a user who may open the agent socket.
app_machine() {
    local name="$1" image="$2" bootstrap="$3" tools="$4" kind="$5"
    docker rm -f "$name" >/dev/null 2>&1 || true
    APP_CONTAINER="$name"
    docker_systemd_start "$name" "$image" "$bootstrap"
    cexec "$name" "$tools"
    pkg_install "$kind" "$name" "$PKGS_A"
    local missing
    missing="$(docker exec "$name" bash -c 'ldd /usr/bin/uplink-ui /usr/bin/uplink-agent 2>&1 | grep "not found"' || true)"
    [[ -z "$missing" ]] || die "the packaged binaries do not run on $image: $missing"
    wait_active "$name"
    # Before any session starts: group membership is read at sign-in.
    cexec "$name" "useradd --create-home --user-group $APP_USER && usermod -aG arcane-uplink $APP_USER"
}

# app_wait_running <container> - sets APP_PID once one connected app runs A.
app_wait_running() {
    local name="$1"
    check "the app connected to the service" wait_until app_connected "$name"
    local pids
    read -r -a pids <<<"$(app_pids "$name")"
    check "exactly one app process before the upgrade (${pids[*]:-none})" test "${#pids[@]}" = 1
    APP_PID="${pids[0]}"
    check "the app runs the installed A binary" test "$(running_sha "$name" "$APP_PID")" = "$(ui_sha "$name")"
}

# app_open_leg <kind> <on|off> - app open in a plain session during A -> B.
app_open_leg() {
    local kind="$1" setting="$2" image bootstrap tools
    if [[ "$kind" == deb ]]; then
        image="$DEB_IMAGE" bootstrap="$DEB_BOOTSTRAP" tools="$APP_DEB_TOOLS"
    else
        image="$RPM_IMAGE" bootstrap="$RPM_BOOTSTRAP" tools="$APP_RPM_TOOLS"
    fi
    local name="arcane-uplink-app-$setting-$kind" started=$SECONDS
    echo "=== $kind ($image): app open during A -> B, restart after update $setting ==="
    app_machine "$name" "$image" "$bootstrap" "$tools" "$kind"
    # On is the default, so that leg must not write a settings file.
    if [[ "$setting" == off ]]; then
        docker exec "$name" runuser -u "$APP_USER" -- bash -c \
            "mkdir -p '${APP_CONFIG%/*}' && echo '{\"restart_after_update\": false}' >'$APP_CONFIG'"
    fi
    docker exec -d "$name" runuser -u "$APP_USER" -- dbus-run-session -- bash "$APP_SESSION" run app
    app_wait_running "$name"
    local sha_a sha_b pid_a="$APP_PID"
    sha_a="$(ui_sha "$name")"

    pkg_install "$kind" "$name" "$PKGS_B"
    wait_active "$name"
    sha_b="$(ui_sha "$name")"
    check "the installed app binary changed" test "$sha_a" != "$sha_b"
    # Without this line the app never saw the update, and "not restarted"
    # would prove nothing.
    check "the app noticed the update and may restart itself" \
        wait_until app_logged "$name" "restart: the app was updated (restart by hand: false)"

    if [[ "$setting" == on ]]; then
        check "one new app process runs the B binary (old pid $pid_a)" wait_until app_replaced "$name" "$pid_a" "$sha_b"
        sleep "$APP_SETTLE"
        check "it is still the only one ${APP_SETTLE}s later" app_replaced "$name" "$pid_a" "$sha_b"
    else
        sleep "$APP_SETTLE"
        check "the old app is still the only app process (pid $pid_a)" only_app "$name" "$pid_a"
        check "it still runs the A binary" test "$(running_sha "$name" "$pid_a")" = "$sha_a"
        check "no second copy was started" test "$(docker exec "$name" grep -cF 'restart: started a new instance' "$APP_LOG" || true)" = 0
        check "the setting is still off" docker exec "$name" grep -Eq '"restart_after_update": *false' "$APP_CONFIG"
    fi
    app_cleanup
    echo "=== $kind, restart $setting: PASS ($(( SECONDS - started ))s) ==="
}

# app_autostart_leg - the app inside the unit systemd generates for an XDG
# autostart entry, restart setting on by default. The unit has ExitType=cgroup,
# so the restarted copy must survive the old process.
app_autostart_leg() {
    local name="arcane-uplink-app-autostart" started=$SECONDS
    echo "=== deb ($DEB_IMAGE): app in an autostart unit during A -> B ==="
    app_machine "$name" "$DEB_IMAGE" "$DEB_BOOTSTRAP" "$APP_DEB_TOOLS && $APP_USER_SESSION_TOOLS" deb

    local uid
    uid="$(docker exec "$name" id -u "$APP_USER")"
    local bus_env=(env "XDG_RUNTIME_DIR=/run/user/$uid" "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus")
    local as_user=(docker exec "$name" runuser -u "$APP_USER" -- "${bus_env[@]}")
    docker exec "$name" loginctl enable-linger "$APP_USER"
    check "the systemd user session started" wait_until "${as_user[@]}" systemctl --user show-environment

    docker exec -d "$name" runuser -u "$APP_USER" -- "${bus_env[@]}" bash "$APP_SESSION" run desktop
    check "display and fake desktop are up" wait_until docker exec "$name" test -f /tmp/uplink-app/ready

    "${as_user[@]}" bash -c 'mkdir -p "$HOME/.config/autostart" && printf "%s\n" "[Desktop Entry]" "Type=Application" \
        "Name=Arcane Uplink" "Exec=/usr/bin/uplink-ui --autostart" >"$HOME/.config/autostart/uplink-ui.desktop"'
    "${as_user[@]}" systemctl --user set-environment DISPLAY=:99 XDG_CURRENT_DESKTOP=fake ICED_BACKEND=tiny-skia
    "${as_user[@]}" systemctl --user daemon-reload
    local unit
    unit="$("${as_user[@]}" systemctl --user list-unit-files --no-legend 'app-*@autostart.service' |
        awk '/uplink/ {print $1}')"
    [[ -n "$unit" ]] || die "the XDG autostart generator made no unit for uplink-ui.desktop"
    check "$unit has ExitType=cgroup" test "$("${as_user[@]}" systemctl --user show -p ExitType --value "$unit")" = cgroup
    "${as_user[@]}" systemctl --user start "$unit"

    app_wait_running "$name"
    local pid_a="$APP_PID" sha_a sha_b
    sha_a="$(ui_sha "$name")"
    check "the app is inside $unit" docker exec "$name" grep -qF '@autostart.service' "/proc/$pid_a/cgroup"

    pkg_install deb "$name" "$PKGS_B"
    wait_active "$name"
    sha_b="$(ui_sha "$name")"
    check "the installed app binary changed" test "$sha_a" != "$sha_b"
    check "the app noticed the update and may restart itself" \
        wait_until app_logged "$name" "restart: the app was updated (restart by hand: false)"
    check "one new app process runs the B binary (old pid $pid_a)" wait_until app_replaced "$name" "$pid_a" "$sha_b"
    sleep "$APP_SETTLE"
    check "it is still the only one ${APP_SETTLE}s later" app_replaced "$name" "$pid_a" "$sha_b"
    check "the autostart unit is still active" test "$("${as_user[@]}" systemctl --user is-active "$unit" || true)" = active
    app_cleanup
    echo "=== autostart unit: PASS ($(( SECONDS - started ))s) ==="
}

# test_app <kind>
test_app() {
    require_set "$PKGS_A" "$1"
    require_set "$PKGS_B" "$1"
    app_open_leg "$1" on
    app_open_leg "$1" off
    if [[ "$1" == deb ]]; then app_autostart_leg; fi
}
