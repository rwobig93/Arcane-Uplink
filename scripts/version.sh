#!/usr/bin/env bash
# Thin wrapper around `cargo xtask version`. See CONTRIBUTING.md "Scripts".
# Usage: scripts/version.sh <current|next|write <X.Y.Z>|check|lint <range> [--title "<subject>"]>
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo xtask version "$@"
