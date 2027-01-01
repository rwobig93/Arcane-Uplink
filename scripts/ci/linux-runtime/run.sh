#!/usr/bin/env bash
# Linux runtime checks that a Windows-hosted run cannot cover, run headless in
# the ui-build image: the tray icon over StatusNotifierItem, desktop
# notifications and their click action, and kernel uevents reaching the Events
# store. A fake desktop (fake_desktop.py) owns the session bus services the
# app talks to; the real release agent and app run against it under Xvfb.
#
# Usage: scripts/ci/linux-runtime/run.sh [--privileged] [--skip-build]
#   --privileged  also run the steps that need kernel module access
#                 (modprobe scsi_debug for a hot-pluggable disk); without it
#                 they are reported as SKIPPED
#   --skip-build  reuse the release binaries already in the target volume
# Environment:
#   LINUX_RUNTIME_OUT  summary and log directory (default temp/linux-runtime)
#
# The host invocation builds the ui-build image and re-runs this script inside
# it; `--inside` (container) and `--session` (under dbus-run-session) are
# internal stages.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
IMAGE="arcane-uplink-app-linux:latest"
DISPLAY_NUM=99
SOCKET=/run/arcane-uplink/agent.sock
# Packaged service account name, which clients trust as a server identity; the
# uid is outside the system range so its connections count as a user's own.
AGENT_USER=arcane-uplink
AGENT_UID=1500
WAIT_SECONDS=${LINUX_RUNTIME_WAIT:-45}

log() { printf '== %s\n' "$*" >&2; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

# ---------------------------------------------------------------- host stage

host_stage() {
	local privileged=0 skip_build=0
	for arg in "$@"; do
		case "$arg" in
			--privileged) privileged=1 ;;
			--skip-build) skip_build=1 ;;
			*) die "unknown option '$arg'" ;;
		esac
	done
	command -v docker >/dev/null || die "docker is required"

	local channel
	channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$REPO_ROOT/rust-toolchain.toml" | head -1)"
	[[ -n "$channel" ]] || die "no channel in rust-toolchain.toml"
	log "building $IMAGE (RUST_VERSION=$channel)"
	docker build -q --build-arg "RUST_VERSION=$channel" -t "$IMAGE" "$(native_path "$REPO_ROOT/docker/ui-build")" >/dev/null

	local out="${LINUX_RUNTIME_OUT:-$REPO_ROOT/temp/linux-runtime}"
	mkdir -p "$out"
	local run_args=(--rm --cap-add NET_ADMIN)
	((privileged)) && run_args+=(--privileged)
	MSYS_NO_PATHCONV=1 docker run "${run_args[@]}" \
		--mount "type=bind,source=$(native_path "$REPO_ROOT"),target=/work" \
		--mount "type=bind,source=$(native_path "$out"),target=/out" \
		-v arcane-uplink-linux-target:/target \
		-v arcane-uplink-cargo-registry:/usr/local/cargo/registry \
		-v arcane-uplink-rustup:/usr/local/rustup \
		-e CARGO_TARGET_DIR=/target -e CARGO_INCREMENTAL=0 \
		-e "LINUX_RUNTIME_PRIVILEGED=$privileged" -e "LINUX_RUNTIME_SKIP_BUILD=$skip_build" \
		-e LINUX_RUNTIME_WAIT \
		-w /work "$IMAGE" bash /work/scripts/ci/linux-runtime/run.sh --inside
}

# Docker Desktop on Windows needs a drive-letter path for bind mounts.
native_path() {
	if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else printf '%s' "$1"; fi
}

# ----------------------------------------------------------- container stage

inside_stage() {
	log "installing the headless desktop packages"
	export DEBIAN_FRONTEND=noninteractive
	apt-get update -qq >/dev/null
	apt-get install -y -qq --no-install-recommends \
		xvfb xauth dbus python3-dbus python3-gi iproute2 jq sqlite3 x11-utils \
		fonts-dejavu-core kmod >/dev/null
	getent passwd "$AGENT_USER" >/dev/null ||
		useradd --uid "$AGENT_UID" --user-group --no-create-home --shell /usr/sbin/nologin "$AGENT_USER"

	if [[ "${LINUX_RUNTIME_SKIP_BUILD:-0}" != 1 ]]; then
		log "building the release agent and app"
		local attempt
		for attempt in 1 2 3; do
			cargo build --release -j 4 -p uplink-agent -p uplink-app && break
			[[ $attempt -lt 3 ]] || die "release build failed"
			log "build failed (attempt $attempt), retrying"
		done
	fi
	[[ -x /target/release/uplink-agent && -x /target/release/uplink-ui ]] ||
		die "release binaries missing in /target/release"

	exec dbus-run-session -- bash "$SCRIPT_DIR/run.sh" --session
}

# ------------------------------------------------------------- session stage

WORK=
RESULTS=
PIDS=()

record() { # name status detail
	jq -cn --arg name "$1" --arg status "$2" --arg detail "$3" \
		'{name: $name, status: $status, detail: $detail}' >>"$RESULTS"
	printf '%-6s %s - %s\n' "$2" "$1" "$3" >&2
}

pass() { record "$1" PASS "${2:-}"; }
fail() { record "$1" FAIL "${2:-}"; }
skip() { record "$1" SKIPPED "${2:-}"; }

# Polls "$@" until it succeeds or WAIT_SECONDS pass.
wait_for() {
	local deadline=$((SECONDS + WAIT_SECONDS))
	until "$@" 2>/dev/null; do
		((SECONDS < deadline)) || return 1
		sleep 0.5
	done
}

state() { jq -r "$1" "$WORK/desktop.json"; }

cleanup() {
	local pid
	for pid in "${PIDS[@]}"; do
		kill "$pid" 2>/dev/null || true
	done
	wait 2>/dev/null || true
	if [[ -n "$RESULTS" && -s "$RESULTS" ]]; then
		jq -s '{passed: (map(select(.status == "PASS")) | length),
		        failed: (map(select(.status == "FAIL")) | length),
		        skipped: (map(select(.status == "SKIPPED")) | length),
		        checks: .}' "$RESULTS" >/out/summary.json
		cp -r "$WORK/logs" /out/ 2>/dev/null || true
		cp "$(ui_log)" /out/logs/host-ui.log 2>/dev/null || true
		sqlite3 "file:$WORK/data/store.db?mode=ro" "select kind, title from events" >/out/logs/events.txt 2>&1 || true
		cp "$WORK/desktop.json" /out/desktop.json 2>/dev/null || true
	fi
}

start_background() { # name command...
	local name=$1
	shift
	"$@" >"$WORK/logs/$name.log" 2>&1 &
	PIDS+=("$!")
}

start_stack() {
	WORK="$(mktemp -d)"
	RESULTS="$WORK/results.jsonl"
	mkdir -p "$WORK"/{data,agent-logs,logs,home,run,bin} /run/arcane-uplink
	chmod 700 "$WORK/run"
	# The agent runs as the service account clients trust, and the connector as
	# the same user: an unprivileged agent only maps its own user's sockets, and
	# first connections from system processes (uid below 1000, root included)
	# are dropped by default.
	chmod 711 "$WORK"
	chown "$AGENT_USER:$AGENT_USER" "$WORK/data" "$WORK/agent-logs" /run/arcane-uplink
	rm -rf /out/logs /out/summary.json
	: >"$RESULTS"
	trap cleanup EXIT

	export HOME="$WORK/home" XDG_RUNTIME_DIR="$WORK/run" XDG_STATE_HOME="$WORK/state"
	export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share"
	export XDG_CURRENT_DESKTOP=fake DISPLAY=":$DISPLAY_NUM"
	# No GPU in the container; the software renderer is what a CI run has.
	export ICED_BACKEND=tiny-skia

	start_background xvfb Xvfb ":$DISPLAY_NUM" -screen 0 1280x800x24
	wait_for test -S "/tmp/.X11-unix/X$DISPLAY_NUM" || die "Xvfb did not start"

	start_background fake-desktop python3 "$SCRIPT_DIR/fake_desktop.py" serve --out "$WORK/desktop.json"
	wait_for grep -q ready "$WORK/logs/fake-desktop.log" || die "fake desktop did not start"

	start_background agent setpriv --reuid="$AGENT_UID" --regid="$AGENT_UID" --clear-groups \
		/target/release/uplink-agent console \
		--endpoint "$SOCKET" --data-dir "$WORK/data" --log-dir "$WORK/agent-logs"
	wait_for test -S "$SOCKET" || die "agent socket did not appear"

	# --autostart keeps the main window hidden so a notification click has
	# something to reveal.
	start_background ui /target/release/uplink-ui --autostart
	UI_PID=${PIDS[-1]}
}

ui_log() { printf '%s' "$XDG_STATE_HOME/arcane-uplink/logs/uplink-ui.log"; }

# Map state of the main window as the X server reports it.
main_window_state() {
	local id
	id="$(xwininfo -root -tree | sed -n 's/^ *\(0x[0-9a-f]*\) "Arcane Uplink".*/\1/p' | head -1)"
	[[ -n "$id" ]] || { echo none; return; }
	xwininfo -id "$id" | sed -n 's/^ *Map State: *//p'
}

check_tray() {
	if ! wait_for jq -e '.tray.items | length > 0' "$WORK/desktop.json" >/dev/null; then
		fail tray-registered "no StatusNotifierItem registered with the watcher"
		return
	fi
	local pixels
	pixels="$(state '.tray.items[0].icon_pixmaps | map(.opaque_pixels) | add // 0')"
	if [[ "$pixels" -gt 0 ]]; then
		pass tray-icon "$(state '.tray.items[0] | "\(.service) \(.icon_pixmaps | length) pixmap(s)"')"
	else
		fail tray-icon "item has no drawn icon pixmap"
	fi

	# The menu fills in once the app has its agent state; re-read until the
	# connection header shows.
	menu_ready() {
		python3 "$SCRIPT_DIR/fake_desktop.py" refresh
		jq -e '[.tray.items[0].menu[].label] | any(startswith("Service: connected"))' "$WORK/desktop.json" >/dev/null
	}
	wait_for menu_ready || true
	local labels
	labels="$(state '[.tray.items[0].menu[] | select(.type != "separator") | .label] | join(" | ")')"
	local missing=()
	local want
	for want in '^Service:' '^(Show|Open) Arcane Uplink$' '^Hide( window)?$' '^Events( \(|$)' '^(Hide|Show) widgets$' '^Quit$'; do
		jq -e --arg re "$want" '[.tray.items[0].menu[].label] | any(test($re))' "$WORK/desktop.json" >/dev/null ||
			missing+=("$want")
	done
	if ((${#missing[@]} == 0)); then
		pass tray-menu "$labels"
	else
		fail tray-menu "missing ${missing[*]} in: $labels"
	fi
}

# An executable whose name carries markup characters makes its first outbound
# connection: the agent records a "New network app" event (default
# criticality Event), which the app raises as a desktop notification. The
# executable name reaches the title unchanged, so the notification must carry
# it escaped.
force_event() {
	local name='a&b<c>' target=10.99.0.1
	ip link add dummy0 type dummy
	ip addr add "$target/24" dev dummy0
	ip link set dummy0 up
	cp "$(command -v python3)" "$WORK/bin/$name"
	start_background listener python3 -m http.server 8099 --bind "$target"
	start_background connector setpriv --reuid="$AGENT_UID" --regid="$AGENT_UID" --clear-groups "$WORK/bin/$name" -c '
import socket, time
while True:
    try:
        held = socket.create_connection(("10.99.0.1", 8099))
        break
    except OSError:
        time.sleep(0.2)
time.sleep(120)'
}

check_notification() {
	local before
	before="$(main_window_state)"
	force_event
	local select='[.notifications[] | select(.summary | contains("a&amp;b&lt;c&gt;"))]'
	if ! wait_for jq -e "$select | length > 0" "$WORK/desktop.json" >/dev/null; then
		fail notification "no Notify carrying the escaped application name; saw: $(state '[.notifications[].summary] | join(" | ")')"
		return
	fi
	local count raw
	count="$(state "$select | length")"
	# Raw markup characters would be parsed by the notification server.
	raw="$(state "$select | map(.summary, .body) | map(select(test(\"[<>]|&(?!(amp|lt|gt);)\"))) | length")"
	if [[ "$count" -eq 1 && "$raw" -eq 0 ]]; then
		pass notification-escaped "one Notify: $(state "${select}[0].summary")"
	else
		fail notification-escaped "notifies=$count unescaped_fields=$raw"
	fi
	if jq -e "${select}[0].actions | index(\"default\") != null" "$WORK/desktop.json" >/dev/null; then
		pass notification-action-offered "actions: $(state "${select}[0].actions | join(\",\")")"
	else
		fail notification-action-offered "the default action was not offered"
	fi

	if [[ "$before" == IsViewable ]]; then
		fail notification-click "main window was already visible before the click"
		return
	fi
	python3 "$SCRIPT_DIR/fake_desktop.py" invoke --action default
	if wait_for window_viewable; then
		pass notification-click "main window $before -> IsViewable"
	else
		fail notification-click "main window stayed $(main_window_state) after ActionInvoked"
	fi
	# Under X11 the window is raised without the token, so the app's log is the proof.
	if wait_for grep -q 'click came with an activation token' "$(ui_log)"; then
		pass notification-token "the app received the token sent before ActionInvoked"
	else
		fail notification-token "the app logged no activation token for the click"
	fi
}

window_viewable() { [[ "$(main_window_state)" == IsViewable ]]; }

window_hidden() { [[ "$(main_window_state)" != IsViewable ]]; }

tray_tokens() { grep -c 'tray: click came with an activation token' "$(ui_log)" || true; }

tray_tokens_above() { [[ "$(tray_tokens)" -gt "$1" ]]; }

# Hides the main window through the tray menu, then shows it with the given click
# and expects the click's activation token to reach the app.
check_tray_event() { # name fake-desktop-arguments...
	local name=$1 before
	shift
	python3 "$SCRIPT_DIR/fake_desktop.py" refresh
	if ! python3 "$SCRIPT_DIR/fake_desktop.py" tray-menu --label 'Hide window' || ! wait_for window_hidden; then
		fail "$name" "the 'Hide window' row did not hide the main window"
		return
	fi
	before="$(tray_tokens)"
	if ! python3 "$SCRIPT_DIR/fake_desktop.py" "$@"; then
		fail "$name" "the fake desktop found nothing to click"
	elif ! wait_for window_viewable; then
		fail "$name" "main window stayed $(main_window_state)"
	elif ! wait_for tray_tokens_above "$before"; then
		fail "$name" "the app logged no activation token"
	else
		pass "$name" "main window hidden -> IsViewable, token received"
	fi
}

check_tray_events() {
	check_tray_event tray-click tray-click --token fake-tray-1
	# Some hosts send the token just after the click it belongs to.
	check_tray_event tray-click-late-token tray-click --token fake-tray-2 --late
	check_tray_event tray-menu-click tray-menu --label 'Open Arcane Uplink' --token fake-tray-3
}

DEVICE_SQL="select count(*) from events where kind in ('device_added','device_removed') or kind like 'hardware_changed.%'"

device_event_count() { sqlite3 "file:$WORK/data/store.db?mode=ro" "$DEVICE_SQL"; }

device_events_above() { [[ "$(device_event_count)" -gt "$1" ]]; }

# Kernel uevents for a physical-looking device. Virtual devices are ignored by
# design, so this needs a module that creates a real bus device.
check_device_events() {
	if [[ "${LINUX_RUNTIME_PRIVILEGED:-0}" != 1 ]]; then
		skip device-events "SKIPPED (needs --privileged)"
		return
	fi
	local baseline
	baseline="$(device_event_count)"
	if ! modprobe scsi_debug add_host=1 num_tgts=1 dev_size_mb=8 2>"$WORK/logs/modprobe.log"; then
		skip device-events "SKIPPED (scsi_debug unavailable on this kernel: $(head -1 "$WORK/logs/modprobe.log"))"
		return
	fi
	if wait_for device_events_above "$baseline"; then
		pass device-added "$(sqlite3 "file:$WORK/data/store.db?mode=ro" "select group_concat(kind || ': ' || title, '; ') from events where kind in ('device_added','device_removed') or kind like 'hardware_changed.%'")"
	else
		fail device-added "no device or hardware event after loading scsi_debug"
	fi
	local added
	added="$(device_event_count)"
	rmmod scsi_debug 2>"$WORK/logs/rmmod.log" || true
	if wait_for device_events_above "$added"; then
		pass device-removed "an event followed unloading scsi_debug"
	else
		fail device-removed "no device or hardware event after unloading scsi_debug"
	fi
}

check_no_panic() {
	local found
	found="$(grep -il 'panicked at\|thread .* panicked\|stack overflow' \
		"$WORK"/logs/*.log "$WORK"/agent-logs/* "$(ui_log)" 2>/dev/null || true)"
	if [[ -n "$found" ]]; then
		fail no-panic "panic text in: $found"
	elif ! kill -0 "$UI_PID" 2>/dev/null; then
		fail no-panic "the app exited during the run"
	else
		pass no-panic "app and agent still running, no panic text in their logs"
	fi
}

main() {
	start_stack
	check_tray
	check_notification
	check_tray_events
	check_device_events
	check_no_panic
	jq -s . "$RESULTS" >/dev/null
	! grep -q '"status":"FAIL"' "$RESULTS"
}

case "${1:-}" in
	--inside) inside_stage ;;
	--session) main ;;
	*) host_stage "$@" ;;
esac
