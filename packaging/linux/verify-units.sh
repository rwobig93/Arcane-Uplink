#!/usr/bin/env bash
# Lints the Linux files the deb/rpm ship from
# crates/uplink-agent/dist/linux/ in three steps:
#   1. polkit rules - behaviour test with node (packaging/linux/tests/
#      polkit-rules.test.mjs): the agent account may start exactly
#      arcane-uplink-update.service and arcane-uplink-disk-setup.service and
#      nothing else.
#   2. systemd units - `systemd-analyze verify` for arcane-uplink-agent.service,
#      arcane-uplink-update.service, arcane-uplink-disk-setup.service, the sockets of the root helpers
#      (arcane-uplink-act, arcane-uplink-smart) and an instance of each
#      helper's service inside a throwaway Debian container (systemd is not in docker/ui-build; a stub /usr/bin/uplink-agent and
#      the service account satisfy verify's ExecStart/User checks).
#   3. maintainer scripts - scriptlet-upgrade-test.sh, which builds throwaway
#      deb/rpm packages around the real postinst/prerm/%post/%preun/%postun
#      and proves the install/upgrade/remove service-state contract against
#      real dpkg and rpm. Needs no package build output, which is
#      why it belongs here rather than in test-matrix.sh.
#
# Prerequisites: node (18+) on PATH, docker.
# Usage: packaging/linux/verify-units.sh [--no-docker]
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=packaging/linux/lib/docker-systemd.sh
. "$SCRIPT_DIR/lib/docker-systemd.sh"
cd "$SCRIPT_DIR/../.."

# Windows docker.exe splits `-v` on ':', so the repo root has to be the
# backslash form here too - see arcane_repo_root in lib/docker-systemd.sh
# (which also exports MSYS_NO_PATHCONV).
REPO_ROOT="$(arcane_repo_root)"

echo "=== polkit rules (node --test) ==="
node --test packaging/linux/tests/polkit-rules.test.mjs

if [[ "${1:-}" == "--no-docker" ]]; then
    exit 0
fi

echo "=== systemd-analyze verify (debian:13) ==="
docker run --rm -e DEBIAN_FRONTEND=noninteractive -v "${REPO_ROOT}:/workspace:ro" debian:13 bash -euc '
    apt-get update -qq >/dev/null
    apt-get install -y -qq --no-install-recommends systemd >/dev/null
    install -m755 /bin/true /usr/bin/uplink-agent
    getent passwd arcane-uplink >/dev/null || useradd --system --no-create-home arcane-uplink
    mkdir -p /tmp/units
    cp /workspace/crates/uplink-agent/dist/linux/*.service /workspace/crates/uplink-agent/dist/linux/*.socket /tmp/units/
    chmod 644 /tmp/units/*
    systemctl --version | head -1
    # Fails on errors (bad directives, missing ExecStart binary, bad values);
    # prints warnings for unknown settings. The helper templates are
    # verified as an instance (their sockets spawn one per connection).
    for helper in act smart; do
        cp "/tmp/units/arcane-uplink-$helper@.service" "/tmp/units/arcane-uplink-$helper@verify.service"
    done
    out="$(systemd-analyze verify /tmp/units/arcane-uplink-agent.service /tmp/units/arcane-uplink-update.service /tmp/units/arcane-uplink-disk-setup.service /tmp/units/arcane-uplink-act.socket "/tmp/units/arcane-uplink-act@verify.service" /tmp/units/arcane-uplink-smart.socket "/tmp/units/arcane-uplink-smart@verify.service" 2>&1)" || { echo "$out"; exit 1; }
    echo "${out:-no findings}"
    if grep -Ei "unknown|invalid|failed" <<<"$out"; then
        echo "systemd-analyze reported problems" >&2
        exit 1
    fi
'

echo "=== deb/rpm maintainer-script upgrade contract ==="
bash "$SCRIPT_DIR/scriptlet-upgrade-test.sh"

echo "=== verify-units: PASS ==="
