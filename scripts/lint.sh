#!/usr/bin/env bash
# Thin wrapper around `cargo xtask lint` (fmt --check, clippy -D warnings,
# cargo-deny licences, eslint, prettier --check, JS licence check). See
# CONTRIBUTING.md "Scripts".
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask lint
