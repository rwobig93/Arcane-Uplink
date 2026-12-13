#!/usr/bin/env bash
# Linux counterpart of scripts/perf/Measure-DiskScan.ps1 for the walker.
#
# Builds crates/uplink-osops/examples/diskscan_bench.rs in release,
# generates a synthetic tree under target/perf/diskscan-tree/ if missing (or
# scans the roots given), runs three warm scans plus one cancel run, writes
# target/perf/results/diskscan-<timestamp>.json with median and spread and
# prints pass/fail per budget metric. Exits non-zero when a budget is
# missed, naming the metric.
#
# Cold runs: pass --cold after dropping the page cache as root
# (`sync; echo 3 > /proc/sys/vm/drop_caches`); the script drops it itself
# before each run when it runs as root.
#
# Usage:
#   scripts/perf/measure-disk-scan.sh [--cold] [--entries N] [--runs N] [root...]
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

cold=false
entries=1000000
runs=3
cancel_after_ms=500
roots=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --cold) cold=true; shift ;;
    --entries) entries="$2"; shift 2 ;;
    --runs) runs="$2"; shift 2 ;;
    --cancel-after-ms) cancel_after_ms="$2"; shift 2 ;;
    *) roots+=("$1"); shift ;;
  esac
done

if pgrep -x cargo >/dev/null || pgrep -x rustc >/dev/null; then
  echo "cargo or rustc is running; a concurrent build invalidates the measurement" >&2
  exit 1
fi

cargo build --release -p uplink-osops --example diskscan_bench
bench=target/release/examples/diskscan_bench

if [[ ${#roots[@]} -eq 0 ]]; then
  tree=target/perf/diskscan-tree
  "$bench" --generate "$tree" --entries "$entries" >/dev/null
  roots=("$tree")
fi
root_args=()
for root in "${roots[@]}"; do root_args+=(--root "$root"); done

drop_caches() {
  if [[ "$cold" == true && $EUID -eq 0 ]]; then
    sync
    echo 3 > /proc/sys/vm/drop_caches
  fi
}

cold_args=()
[[ "$cold" == true ]] && cold_args=(--cold)

out_dir=target/perf/results
mkdir -p "$out_dir"
stamp=$(date -u +"%Y-%m-%dT%H-%M-%SZ")
json_path="$out_dir/diskscan-$stamp.json"

[[ "$cold" == true ]] || "$bench" "${root_args[@]}" >/dev/null
results=()
for ((i = 1; i <= runs; i++)); do
  drop_caches
  results+=("$("$bench" "${root_args[@]}" "${cold_args[@]}")")
done
drop_caches
cancel_json=$("$bench" "${root_args[@]}" --cancel-after-ms "$cancel_after_ms")

field() { sed -n "s/.*\"$2\":\([0-9.]*\|null\).*/\1/p" <<<"$1"; }
median() { sort -g | awk '{v[NR]=$1} END {if (NR%2) print v[(NR+1)/2]; else print (v[NR/2]+v[NR/2+1])/2}'; }
spread() { sort -g | awk 'NR==1 {min=$1} {max=$1} END {print max-min}'; }
series() { for json in "${results[@]}"; do field "$json" "$1"; done; }

entries_seen=$(field "${results[0]}" entries)
elapsed_median=$(series elapsed_ms | median)
elapsed_spread=$(series elapsed_ms | spread)
rate_median=$(series entries_per_sec | median)
retained_median=$(series retained_bytes | median)
peak_median=$(series peak_rss_bytes | median)
cancel_latency=$(field "$cancel_json" cancel_latency_ms)

scale=$(awk -v e="$entries_seen" 'BEGIN {print (e > 1000000 ? 1000000 / e : 1)}')
failures=()
awk -v r="$rate_median" 'BEGIN {exit !(r < 100000)}' && failures+=("throughput $rate_median entries/s under 100000")
awk -v b="$retained_median" -v s="$scale" 'BEGIN {exit !(b * s > 80 * 1048576)}' && failures+=("retained memory over 80 MB per 1M entries")
awk -v b="$peak_median" -v s="$scale" 'BEGIN {exit !(b * s > 150 * 1048576)}' && failures+=("peak RSS over 150 MB per 1M entries")
if [[ -z "$cancel_latency" || "$cancel_latency" == null ]]; then
  failures+=("cancel latency not measured (the scan finished before the cancel)")
elif awk -v c="$cancel_latency" 'BEGIN {exit !(c > 250)}'; then
  failures+=("cancel latency $cancel_latency ms over 250 ms")
fi

machine=$(printf '{"hostname":"%s","kernel":"%s","cpuModel":"%s","logicalCores":%s,"loadAvg":"%s"}' \
  "$(hostname)" "$(uname -r)" "$(awk -F: '/model name/ {print $2; exit}' /proc/cpuinfo | sed 's/^ *//')" \
  "$(nproc)" "$(cut -d' ' -f1-3 /proc/loadavg)")
runs_json=$(IFS=,; echo "${results[*]}")
failures_json=$(printf '"%s",' "${failures[@]+"${failures[@]}"}" | sed 's/,$//')
cat >"$json_path" <<EOF
{"source":"walker","cold":$cold,"entries":$entries_seen,"runs":[$runs_json],"cancelRun":$cancel_json,
"summary":{"elapsed_ms":{"median":$elapsed_median,"spread":$elapsed_spread},"entries_per_sec":{"median":$rate_median},
"retained_bytes":{"median":$retained_median},"peak_rss_bytes":{"median":$peak_median}},
"cancelLatencyMs":${cancel_latency:-null},"machine":$machine,"failures":[$failures_json]}
EOF

echo "Results: $json_path"
echo "elapsed median ${elapsed_median} ms (spread ${elapsed_spread} ms), ${rate_median} entries/s"
echo "retained ${retained_median} bytes, peak RSS ${peak_median} bytes, cancel ${cancel_latency} ms"
if [[ ${#failures[@]} -gt 0 ]]; then
  printf 'FAIL: %s\n' "${failures[@]}" >&2
  exit 1
fi
echo "PASS: every disk scan budget met"
