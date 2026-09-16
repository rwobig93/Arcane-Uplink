#!/usr/bin/env bash
# Thin wrapper around `cargo xtask build`. See CONTRIBUTING.md "Scripts".
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask build
