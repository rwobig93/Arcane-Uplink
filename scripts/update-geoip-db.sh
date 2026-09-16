#!/usr/bin/env bash
# Monthly auto-update entry point for the bundled DB-IP Lite database.
# Thin wrapper around the uplink-enrich `update_geoip_db` example - see
# `crates/uplink-enrich/src/updater.rs` and `CONTRIBUTING.md` "Scripts" for
# why this isn't a `cargo xtask` subcommand.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
exec cargo run --release -p uplink-enrich --example update_geoip_db -- "$@"
