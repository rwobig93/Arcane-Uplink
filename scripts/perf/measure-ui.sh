#!/usr/bin/env bash
# Linux counterpart of scripts/perf/Measure-UiPerf.ps1 (item 4-4).
#
# Samples an already-running Arcane Uplink UI: the Tauri host process plus its
# WebKitGTK helper processes (WebKitWebProcess / WebKitNetworkProcess), once
# per second for a fixed window, and writes JSON to target/perf/results/.
#
# As on Windows, this script does not launch or drive the app and cannot set
# the effects tier - a human starts the app, pins the tier in
# Settings -> Theme, then runs this. $tier only labels the output.
#
# NOT YET RUN ON LINUX: authored on the Windows reference machine, where no
# Linux desktop was available. The first Linux run validates this script too.
#
# Usage:
#   scripts/perf/measure-ui.sh <full|reduced|minimal|auto> [visible|hidden] [route] [window_seconds] [repeats]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

tier="${1:?tier required (full|reduced|minimal|auto) - must already be pinned in Settings}"
state="${2:-visible}"
route="${3:-unspecified}"
window_seconds="${4:-60}"
repeats="${5:-3}"

clock_ticks=$(getconf CLK_TCK)
logical_cores=$(nproc)
out_dir="target/perf/results"
mkdir -p "$out_dir"
stamp=$(date -u +"%Y-%m-%dT%H-%M-%SZ")
json_path="$out_dir/ui-perf-$tier-$state-$stamp.json"

host_pid=$(pgrep -n -f "uplink-ui|arcane-uplink|Arcane Uplink" || true)
if [[ -z "$host_pid" ]]; then
  echo "No Arcane Uplink UI process found. Start the app first (see scripts/perf/README.md)." >&2
  exit 1
fi

# WebKitGTK helpers are children of the host; re-read each sample because they
# are spawned and retired over the life of the app.
family_pids() {
  {
    echo "$host_pid"
    pgrep -P "$host_pid" 2>/dev/null || true
    pgrep -f "WebKitWebProcess|WebKitNetworkProcess|WebKitGPUProcess" 2>/dev/null || true
  } | sort -u
}

cpu_ticks_total() {
  local total=0 t
  for pid in $(family_pids); do
    t=$(awk '{print $14+$15}' "/proc/$pid/stat" 2>/dev/null || echo 0)
    total=$((total + t))
  done
  echo "$total"
}

rss_kb_total() {
  local total=0 r
  for pid in $(family_pids); do
    r=$(awk '/VmRSS/ {print $2}' "/proc/$pid/status" 2>/dev/null || echo 0)
    total=$((total + r))
  done
  echo "$total"
}

gpu_info=$(lspci 2>/dev/null | grep -iE 'vga|3d' | head -1 | cut -d: -f3- | sed 's/^ *//' || echo "unknown")
session_type="${XDG_SESSION_TYPE:-unknown}"

echo "Host PID $host_pid | tier=$tier state=$state route=$route | session=$session_type" >&2

results=""
for i in $(seq 1 "$repeats"); do
  echo "window $i/$repeats (${window_seconds}s)" >&2
  start_ticks=$(cpu_ticks_total)
  start_wall=$(date +%s.%N)

  peak_rss=0
  sum_rss=0
  n=0
  for _ in $(seq 1 "$window_seconds"); do
    sleep 1
    if [[ ! -d "/proc/$host_pid" ]]; then
      echo "UI process exited mid-window" >&2
      exit 1
    fi
    r=$(rss_kb_total)
    [[ "$r" -gt "$peak_rss" ]] && peak_rss=$r
    sum_rss=$((sum_rss + r))
    n=$((n + 1))
  done

  end_ticks=$(cpu_ticks_total)
  end_wall=$(date +%s.%N)

  result=$(awk -v st="$start_ticks" -v et="$end_ticks" -v hz="$clock_ticks" \
      -v sw="$start_wall" -v ew="$end_wall" -v peak="$peak_rss" -v sum="$sum_rss" -v n="$n" \
      -v cores="$logical_cores" '
    BEGIN {
      cpu = (et - st) / hz;
      wall = ew - sw;
      pct = (wall > 0) ? (cpu / wall) * 100 : 0;
      printf "{\"wallSeconds\":%.2f,\"cpuSeconds\":%.3f,\"cpuPercentOfOneCore\":%.2f,\"cpuPercentOfMachine\":%.3f,\"peakTotalRssMb\":%.1f,\"meanTotalRssMb\":%.1f}",
        wall, cpu, pct, pct / cores, peak / 1024, (n > 0 ? (sum / n) / 1024 : 0);
    }')
  echo "$result" >&2
  [[ -n "$results" ]] && results="$results,"
  results="$results$result"
done

cat > "$json_path" <<EOF
{
  "machine": {
    "hostname": "$(hostname)",
    "kernel": "$(uname -r)",
    "logicalCores": $logical_cores,
    "gpu": "$gpu_info",
    "sessionType": "$session_type",
    "capturedAtIso": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  },
  "tier": "$tier",
  "state": "$state",
  "route": "$route",
  "windows": [$results]
}
EOF

echo "JSON written to $json_path" >&2
