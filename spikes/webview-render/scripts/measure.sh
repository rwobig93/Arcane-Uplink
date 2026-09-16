#!/usr/bin/env bash
# Ready-to-run Linux/WebKitGTK measurement pass for spike 0-2.
#
# Not runnable in this sandbox (no Linux desktop hardware, no WebKitGTK
# compositor/GPU - see temp/research/spike-0-2-results.md). Run this on the
# actual target: Ubuntu 24.04 or Fedora (latest), Wayland or X11.
#
# What it does, per plan item 0-2 steps 8-10:
#   1. Builds the Tauri app for Linux (needs the usual Tauri Linux
#      prerequisites: webkit2gtk-4.1, libsoup-3.0, gtk3, appindicator, etc -
#      see https://v2.tauri.app/start/prerequisites/#linux).
#   2. Runs it once per env-var combination (none / DMABUF disabled /
#      compositing disabled / both), sampling CPU%/RSS on the
#      WebKitGTK/WebKitWebProcess subprocess and the host process via `ps`.
#   3. Leaves FPS-by-phase medians to the app's own results/run-*.json
#      (written by the same `finalize_run` Tauri command used on Windows).
#   4. Records GPU vendor/driver (glxinfo/vulkaninfo) alongside each run so
#      results are interpretable (NVIDIA/Wayland is the known-bad
#      combination the env vars target).
#
# Usage:
#   cd spikes/webview-render
#   ./scripts/measure.sh
#
# Requires: pnpm, cargo, a Linux desktop session (Wayland or X11), the
# Tauri Linux build prerequisites, `bc`, `glxinfo` (mesa-utils).

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

RESULTS_DIR="results"
mkdir -p "$RESULTS_DIR"

APP_ID="dev.arcaneuplink.spike.webview-render"
EXE="src-tauri/target/debug/webview-render-spike"

echo "== Recording GPU/driver info =="
GPU_INFO_FILE="$RESULTS_DIR/gpu-info-$(date -u +%Y-%m-%dT%H-%M-%SZ).txt"
{
  echo "session type: ${XDG_SESSION_TYPE:-unknown}"
  echo "desktop: ${XDG_CURRENT_DESKTOP:-unknown}"
  if command -v glxinfo >/dev/null 2>&1; then
    glxinfo -B 2>&1 || true
  else
    echo "glxinfo not installed (apt install mesa-utils / dnf install glx-utils)"
  fi
  if command -v lspci >/dev/null 2>&1; then
    lspci -k | grep -A3 -Ei "vga|3d|display" || true
  fi
} | tee "$GPU_INFO_FILE"

echo
echo "== Building frontend + Tauri app (debug, no bundle) =="
pnpm install
pnpm tauri build --debug --no-bundle

if [ ! -x "$EXE" ]; then
  echo "ERROR: built exe not found at $EXE" >&2
  exit 1
fi

# One measurement pass: launches the app, samples CPU%/RSS on the WebKit
# subprocess(es) + host process once per second until the app self-exits
# (or a generous timeout), writes samples to a CSV.
run_pass() {
  local label="$1"
  shift
  local envs=("$@")

  echo
  echo "== Running pass: $label (env: ${envs[*]:-none}) =="

  local csv="$RESULTS_DIR/cpu-ram-linux-${label}-$(date -u +%Y-%m-%dT%H-%M-%SZ).csv"
  echo "tSec,hostRssKb,hostCpuPct,webkitRssKb,webkitCpuPct,webkitProcCount" > "$csv"

  env "${envs[@]}" "$PWD/$EXE" &
  local host_pid=$!

  local t=0
  local timeout=120
  while kill -0 "$host_pid" 2>/dev/null && [ "$t" -lt "$timeout" ]; do
    # Host (Tauri/Rust) process stats.
    local host_line
    host_line=$(ps -o rss=,pcpu= -p "$host_pid" 2>/dev/null || echo "0 0")
    local host_rss host_cpu
    read -r host_rss host_cpu <<< "$host_line"

    # WebKitGTK subprocess(es) belonging to this app instance. WebKitGTK
    # names its web/network/gpu processes "WebKitWebProcess" /
    # "WebKitNetworkProcess" etc, all children of the host process - filter
    # by parent PID to avoid counting other WebKitGTK apps.
    local webkit_pids
    webkit_pids=$(pgrep -P "$host_pid" -f "WebKit" 2>/dev/null || true)
    local webkit_rss=0
    local webkit_cpu=0
    local webkit_count=0
    if [ -n "$webkit_pids" ]; then
      while read -r wpid; do
        [ -z "$wpid" ] && continue
        local wline
        wline=$(ps -o rss=,pcpu= -p "$wpid" 2>/dev/null || echo "0 0")
        local wrss wcpu
        read -r wrss wcpu <<< "$wline"
        webkit_rss=$(echo "$webkit_rss + ${wrss:-0}" | bc)
        webkit_cpu=$(echo "$webkit_cpu + ${wcpu:-0}" | bc)
        webkit_count=$((webkit_count + 1))
      done <<< "$webkit_pids"
    fi

    echo "$t,$host_rss,$host_cpu,$webkit_rss,$webkit_cpu,$webkit_count" >> "$csv"
    sleep 1
    t=$((t + 1))
  done

  if kill -0 "$host_pid" 2>/dev/null; then
    echo "Timeout reached without self-exit - killing."
    kill -9 "$host_pid" 2>/dev/null || true
  fi

  echo "CPU/RAM samples written to $csv"
}

# Baseline + the three env-var variants called out in plan step 9.
run_pass "baseline"
run_pass "no-dmabuf" WEBKIT_DISABLE_DMABUF_RENDERER=1
run_pass "no-compositing" WEBKIT_DISABLE_COMPOSITING_MODE=1
run_pass "no-dmabuf-no-compositing" WEBKIT_DISABLE_DMABUF_RENDERER=1 WEBKIT_DISABLE_COMPOSITING_MODE=1

echo
echo "== Done =="
echo "FPS-by-phase medians: see $RESULTS_DIR/run-*.json (one per pass, written by the app itself)."
echo "CPU/RAM samples: see $RESULTS_DIR/cpu-ram-linux-*.csv"
echo "GPU/driver info: see $GPU_INFO_FILE"
echo
echo "Manually repeat this whole script under both Wayland and X11 sessions"
echo "(log out and pick the session type at the login screen), and on both"
echo "Ubuntu 24.04 and Fedora (latest), to fill out all 5 target rows plus"
echo "the 3 env-var variants x 2 Linux distros x 2 compositors in"
echo "temp/research/spike-0-2-results.md. Also manually note visible"
echo "scrolling lag/tearing during each run's final ~10s (scroll phase)."
