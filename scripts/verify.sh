#!/usr/bin/env bash
# Thin wrapper around `cargo xtask verify` (every repository check in order,
# one PASS/FAIL/SKIPPED summary). Arguments pass through: --quick (default),
# --full, --only a,b, --skip a,b, --allow-skip. See CONTRIBUTING.md "Checks".
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask verify "$@"
