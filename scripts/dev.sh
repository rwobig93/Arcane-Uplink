#!/usr/bin/env bash
# Thin wrapper around `cargo xtask dev` (cargo run -p uplink-app).
# See CONTRIBUTING.md "Scripts".
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask dev
