#!/usr/bin/env bash
# Thin wrapper around `cargo xtask dev` (pnpm --dir ui tauri dev).
# See CONTRIBUTING.md "Scripts".
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask dev
