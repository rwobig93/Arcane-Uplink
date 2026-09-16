#!/usr/bin/env bash
# Linux counterpart of scripts/perf/Measure-AgentPerf.ps1 (item 4-4).
#
# Starts uplink-agent in console mode against a scratch data directory, lets
# its collectors reach steady state, then samples the agent process once per
# second for a fixed window: CPU from /proc/<pid>/stat (utime+stime) and RSS
# from /proc/<pid>/status (VmRSS). Reports median and spread across repeats
# and writes JSON to target/perf/results/.
#
# Standalone measurement script, not a `cargo xtask` wrapper - same exception
# as scripts/bench-resources.sh (see CONTRIBUTING.md).
#
# NOT YET RUN ON LINUX: authored on the Windows reference machine, where no
# Linux desktop/VM was available. Treat the first Linux run as validating the
# script as well as the agent.
#
# Usage:
#   scripts/perf/measure-agent.sh [idle|load|both] [window_seconds] [repeats]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

scenario="${1:-both}"
window_seconds="${2:-60}"
repeats="${3:-3}"
warmup_seconds="${WARMUP_SECONDS:-20}"
churn_processes="${CHURN_PROCESSES:-40}"

agent_exe="${AGENT_EXE:-target/debug/uplink-agent}"
if [[ ! -x "$agent_exe" ]]; then
  echo "uplink-agent not found at '$agent_exe'. Build it first: cargo build -p uplink-agent" >&2
  exit 1
fi

clock_ticks=$(getconf CLK_TCK)
logical_cores=$(nproc)
out_dir="target/perf/results"
mkdir -p "$out_dir"
stamp=$(date -u +"%Y-%m-%dT%H-%M-%SZ")
json_path="$out_dir/agent-perf-$stamp.json"

# Machine state is recorded with every number: a reading taken while a build
# is running is not a valid reading.
machine_json() {
  local model
  model=$(awk -F: '/model name/ {print $2; exit}' /proc/cpuinfo | sed 's/^ *//')
  local ram_kb
  ram_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
  local loadavg
  loadavg=$(cut -d' ' -f1-3 /proc/loadavg)
  printf '{"hostname":"%s","kernel":"%s","cpuModel":"%s","logicalCores":%s,"totalRamGb":%s,"loadAvg":"%s","elevated":%s,"capturedAtIso":"%s"}' \
    "$(hostname)" "$(uname -r)" "$model" "$logical_cores" "$((ram_kb / 1024 / 1024))" "$loadavg" \
    "$([[ $EUID -eq 0 ]] && echo true || echo false)" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}

cpu_ticks() { awk '{print $14+$15}' "/proc/$1/stat" 2>/dev/null || echo 0; }
rss_kb() { awk '/VmRSS/ {print $2}' "/proc/$1/status" 2>/dev/null || echo 0; }
db_bytes() { find "$1" -name 'store.db*' -printf '%s\n' 2>/dev/null | awk '{s+=$1} END {print s+0}'; }

churn_pids=()
traffic_pid=""

start_load() {
  for _ in $(seq 1 "$churn_processes"); do
    sleep 3600 &
    churn_pids+=($!)
  done
  # Loopback traffic so the network collector has flows to attribute. The
  # achieved rate is reported; this is not a 1 Gbps test.
  ( dd if=/dev/zero bs=64K count=200000 2>/dev/null | cat > /dev/null ) &
  traffic_pid=$!
}

stop_load() {
  for pid in "${churn_pids[@]:-}"; do kill "$pid" 2>/dev/null || true; done
  churn_pids=()
  [[ -n "$traffic_pid" ]] && kill "$traffic_pid" 2>/dev/null || true
  traffic_pid=""
}

run_once() {
  local name="$1"
  local data_dir
  data_dir="target/perf/data-$$-$RANDOM"
  mkdir -p "$data_dir/logs"
  local endpoint="/tmp/arcane-uplink-perf-$$-$RANDOM.sock"

  "$agent_exe" console --endpoint "$endpoint" --data-dir "$data_dir" \
    --log-dir "$data_dir/logs" --log-level info >/dev/null 2>&1 &
  local agent_pid=$!
  sleep 3
  if ! kill -0 "$agent_pid" 2>/dev/null; then
    echo "agent failed to start" >&2
    rm -rf "$data_dir"
    return 1
  fi

  [[ "$name" == "load" ]] && start_load
  sleep "$warmup_seconds"

  local db_before start_ticks start_wall
  db_before=$(db_bytes "$data_dir")
  start_ticks=$(cpu_ticks "$agent_pid")
  start_wall=$(date +%s.%N)

  local peak_rss=0 sum_rss=0 n=0
  for _ in $(seq 1 "$window_seconds"); do
    sleep 1
    local r
    r=$(rss_kb "$agent_pid")
    [[ "$r" -gt "$peak_rss" ]] && peak_rss=$r
    sum_rss=$((sum_rss + r))
    n=$((n + 1))
  done

  local end_ticks end_wall db_after
  end_ticks=$(cpu_ticks "$agent_pid")
  end_wall=$(date +%s.%N)
  db_after=$(db_bytes "$data_dir")

  [[ "$name" == "load" ]] && stop_load
  kill "$agent_pid" 2>/dev/null || true
  wait "$agent_pid" 2>/dev/null || true

  local unavailable
  unavailable=$(grep -hoE "Unavailable|failed to start" "$data_dir"/logs/* 2>/dev/null | sort -u | head -5 | tr '\n' ';' || true)
  rm -rf "$data_dir"

  awk -v st="$start_ticks" -v et="$end_ticks" -v hz="$clock_ticks" \
      -v sw="$start_wall" -v ew="$end_wall" -v peak="$peak_rss" -v sum="$sum_rss" -v n="$n" \
      -v cores="$logical_cores" -v dbb="$db_before" -v dba="$db_after" -v unav="$unavailable" '
    BEGIN {
      cpu = (et - st) / hz;
      wall = ew - sw;
      pct = (wall > 0) ? (cpu / wall) * 100 : 0;
      printf "{\"wallSeconds\":%.2f,\"cpuSeconds\":%.3f,\"cpuPercentOfOneCore\":%.3f,\"cpuPercentOfMachine\":%.4f,\"peakRssMb\":%.1f,\"meanRssMb\":%.1f,\"dbGrowthBytes\":%d,\"dbBytesPerHour\":%d,\"collectorsUnavailable\":\"%s\"}",
        wall, cpu, pct, pct / cores, peak / 1024, (n > 0 ? (sum / n) / 1024 : 0), dba - dbb,
        (wall > 0 ? ((dba - dbb) / wall) * 3600 : 0), unav;
    }'
}

scenarios=()
case "$scenario" in
  both) scenarios=(idle load) ;;
  idle) scenarios=(idle) ;;
  load) scenarios=(load) ;;
  *) echo "unknown scenario '$scenario' (idle|load|both)" >&2; exit 1 ;;
esac

trap 'stop_load' EXIT

echo "{\"machine\":$(machine_json),\"scenarios\":{" > "$json_path"
first_scenario=1
for name in "${scenarios[@]}"; do
  echo "=== scenario: $name ($repeats repeats x ${window_seconds}s) ===" >&2
  [[ $first_scenario -eq 0 ]] && echo "," >> "$json_path"
  first_scenario=0
  printf '"%s":[' "$name" >> "$json_path"
  for i in $(seq 1 "$repeats"); do
    echo "run $i/$repeats" >&2
    [[ $i -gt 1 ]] && echo "," >> "$json_path"
    result=$(run_once "$name")
    echo "$result" >&2
    printf '%s' "$result" >> "$json_path"
  done
  printf ']' >> "$json_path"
done
echo "}}" >> "$json_path"

echo "JSON written to $json_path" >&2
