#!/usr/bin/env bash
# Measures the resources pillar sampler's CPU overhead at a 1s sampling
# cadence for 60s (item 2-1 success criterion: <1% on an 8-core box).
#
# Standalone measurement script (not a `cargo xtask` wrapper - see
# CONTRIBUTING.md): builds and runs the `--ignored` `bench_resources_cpu`
# integration test as its own process and reads that process's CPU time
# from /proc/<pid>/stat, so the result reflects only
# `ResourceSampler::sample`, not the test harness.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

echo "Building bench_resources_cpu (release)..."
cargo test --release -p uplink-collectors --test bench_resources_cpu --no-run

test_bin=$(find target/release/deps -maxdepth 1 -type f -name 'bench_resources_cpu-*' -executable ! -name '*.d' | sort | tail -n1)
if [[ -z "$test_bin" ]]; then
  echo "bench_resources_cpu test binary not found under target/release/deps" >&2
  exit 1
fi

logical_cores=$(nproc)
echo "Running $test_bin for ~60s on a $logical_cores-logical-core machine..."

"$test_bin" --ignored --nocapture &
pid=$!
sleep 2

clock_ticks=$(getconf CLK_TCK)
cpu_ticks() { awk '{print $14+$15}' "/proc/$pid/stat" 2>/dev/null || echo 0; }

start_ticks=$(cpu_ticks)
start_wall=$(date +%s.%N)
sleep 55
end_ticks=$(cpu_ticks)
end_wall=$(date +%s.%N)
wait "$pid" || true

delta_cpu_seconds=$(awk -v a="$start_ticks" -v b="$end_ticks" -v hz="$clock_ticks" 'BEGIN { print (b - a) / hz }')
delta_wall_seconds=$(awk -v a="$start_wall" -v b="$end_wall" 'BEGIN { print b - a }')
pct_of_one_core=$(awk -v c="$delta_cpu_seconds" -v w="$delta_wall_seconds" 'BEGIN { print (c / w) * 100 }')
pct_of_machine=$(awk -v p="$pct_of_one_core" -v n="$logical_cores" 'BEGIN { print p / n }')

echo
echo "CPU time used: ${delta_cpu_seconds}s over ${delta_wall_seconds}s wall time"
echo "Sampler CPU usage: ${pct_of_one_core}% of one core, ${pct_of_machine}% of ${logical_cores} logical cores"
echo "Budget: <1% of the machine's total CPU at 1s sampling interval"
