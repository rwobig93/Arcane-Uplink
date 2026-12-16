#!/usr/bin/env bash
# Reachability drop-localisation lab. Runs inside the privileged
# docker/reachability-lab container with the repo mounted at /work.
#
# Topology (one network namespace each):
#   client 10.0.1.2 - r1 - r2 - r3 - target 10.0.4.2
#   hop 1 = r1 10.0.1.1, hop 2 = r2 10.0.2.2, hop 3 = r3 10.0.3.2, hop 4 = target
#
# Every scenario injects one fault, then runs the lab_scenario test binary
# from the client namespace twice: privileged (trippy-core, root) and degraded
# (ICMP datagram sockets as uid 65534 with no capabilities).
#
# Usage: lab.sh [scenario ...]   (default: all scenarios)
set -euo pipefail

export CARGO_TARGET_DIR=/target
export CARGO_INCREMENTAL=0
export RUSTUP_TOOLCHAIN=1.97.1
readonly NAMESPACES=(client r1 r2 r3 target)
readonly TRANSIT_HOPS=10.0.1.1,10.0.2.2,10.0.3.2
readonly ALL_SCENARIOS=(healthy netem-loss-hop2 iptables-drop-hop3 destination-drop silent-hop2 firewall-silent-hops)
IPT=iptables

log() { printf '== %s\n' "$*" >&2; }

build_lab_binary() {
  log "building lab test binary"
  (cd /work && cargo test -p uplink-collectors --test reachability_lab --no-run) >&2
  (cd /work && cargo test -p uplink-collectors --test reachability_lab --no-run --message-format=json 2>/dev/null) \
    | grep -o '"executable":"[^"]*reachability_lab[^"]*"' \
    | tail -n 1 \
    | sed -e 's/^"executable":"//' -e 's/"$//'
}

teardown() {
  for ns in "${NAMESPACES[@]}"; do
    ip netns del "$ns" 2>/dev/null || true
  done
}

# veth <nsA> <ifA> <cidrA> <nsB> <ifB> <cidrB>
veth() {
  ip link add "$2" netns "$1" type veth peer name "$5" netns "$4"
  ip -n "$1" addr add "$3" dev "$2"
  ip -n "$4" addr add "$6" dev "$5"
  ip -n "$1" link set "$2" up
  ip -n "$4" link set "$5" up
}

setup_topology() {
  log "creating namespaces"
  teardown
  for ns in "${NAMESPACES[@]}"; do
    ip netns add "$ns"
    ip -n "$ns" link set lo up
  done
  veth client c-r1 10.0.1.2/24 r1 r1-c 10.0.1.1/24
  veth r1 r1-r2 10.0.2.1/24 r2 r2-r1 10.0.2.2/24
  veth r2 r2-r3 10.0.3.1/24 r3 r3-r2 10.0.3.2/24
  veth r3 r3-t 10.0.4.1/24 target t-r3 10.0.4.2/24
  ip -n client route add default via 10.0.1.1
  ip -n r1 route add default via 10.0.2.2
  ip -n r2 route add 10.0.1.0/24 via 10.0.2.1
  ip -n r2 route add 10.0.4.0/24 via 10.0.3.2
  ip -n r3 route add default via 10.0.3.1
  ip -n target route add default via 10.0.4.1
  for ns in r1 r2 r3; do
    ip netns exec "$ns" sysctl -qw net.ipv4.ip_forward=1
  done
  # Deterministic hop replies: disable ICMP rate limiting everywhere; the
  # rate-limited scenario drops replies explicitly instead.
  for ns in r1 r2 r3 target; do
    ip netns exec "$ns" sysctl -qw net.ipv4.icmp_ratelimit=0
  done
  ip netns exec client sysctl -qw net.ipv4.ping_group_range="0 2147483647"
  if ! ip netns exec r1 iptables -L -n >/dev/null 2>&1; then
    IPT=iptables-legacy
  fi
}

clear_faults() {
  for ns in "${NAMESPACES[@]}"; do
    ip netns exec "$ns" "$IPT" -F
  done
  ip netns exec r1 tc qdisc del dev r1-r2 root 2>/dev/null || true
}

apply_fault() {
  case "$1" in
    healthy) ;;
    # Link r1 -> r2 loses every packet: loss begins at hop 2.
    netem-loss-hop2) ip netns exec r1 tc qdisc add dev r1-r2 root netem loss 100% ;;
    # r2 stops forwarding towards r3 but still answers TTL expiry: hop 3.
    iptables-drop-hop3) ip netns exec r2 "$IPT" -A FORWARD -i r2-r1 -o r2-r3 -j DROP ;;
    # The destination host drops ICMP: every transit hop answers, hop 4 blamed.
    destination-drop) ip netns exec target "$IPT" -A INPUT -p icmp -j DROP ;;
    # r2 never sends time-exceeded (rate limiting / control-plane policing).
    silent-hop2) ip netns exec r2 "$IPT" -A OUTPUT -p icmp --icmp-type time-exceeded -j DROP ;;
    # A client firewall drops inbound time-exceeded (Windows Firewall pattern).
    firewall-silent-hops) ip netns exec client "$IPT" -A INPUT -p icmp --icmp-type time-exceeded -j DROP ;;
    *) echo "unknown scenario: $1" >&2; return 1 ;;
  esac
}

expectation() {
  case "$1" in
    healthy) echo healthy ;;
    netem-loss-hop2) echo down:2 ;;
    iptables-drop-hop3) echo down:3 ;;
    destination-drop) echo down:4 ;;
    silent-hop2) echo silent-hop:2 ;;
    firewall-silent-hops) echo silent-all ;;
  esac
}

# run_probe <binary> <scenario> <mode>
run_probe() {
  local binary=$1 scenario=$2 mode=$3
  local -a runner=(ip netns exec client)
  if [[ $mode == degraded ]]; then
    runner+=(setpriv --reuid=65534 --regid=65534 --clear-groups --inh-caps=-all --bounding-set=-all)
  fi
  env REACHABILITY_LAB_MODE="$mode" \
    REACHABILITY_LAB_EXPECT="$(expectation "$scenario")" \
    REACHABILITY_LAB_TARGET=10.0.4.2 \
    REACHABILITY_LAB_HOPS="$TRANSIT_HOPS" \
    "${runner[@]}" "$binary" --ignored --exact lab_scenario --nocapture --test-threads=1
}

main() {
  local -a scenarios=("$@")
  if [[ ${#scenarios[@]} -eq 0 ]]; then
    scenarios=("${ALL_SCENARIOS[@]}")
  fi
  local binary
  binary=$(build_lab_binary)
  [[ -x $binary ]] || { echo "lab binary not found: '$binary'" >&2; exit 1; }
  chmod -R a+rX "$(dirname "$binary")"
  setup_topology
  trap teardown EXIT

  local -a results=()
  local failed=0
  for scenario in "${scenarios[@]}"; do
    clear_faults
    apply_fault "$scenario"
    for mode in privileged degraded; do
      log "scenario $scenario ($(expectation "$scenario")) - $mode"
      if run_probe "$binary" "$scenario" "$mode"; then
        results+=("PASS $scenario $mode")
      else
        results+=("FAIL $scenario $mode")
        failed=1
      fi
    done
  done
  clear_faults

  log "results"
  printf '%s\n' "${results[@]}"
  exit "$failed"
}

main "$@"
