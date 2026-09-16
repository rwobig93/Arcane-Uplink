#!/usr/bin/env pwsh
# Monthly auto-update entry point for the bundled DB-IP Lite database.
# Thin wrapper around the uplink-enrich `update_geoip_db` example - see
# `crates/uplink-enrich/src/updater.rs` and `CONTRIBUTING.md` "Scripts" for
# why this isn't a `cargo xtask` subcommand.
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")
cargo run --release -p uplink-enrich --example update_geoip_db -- @args
exit $LASTEXITCODE
