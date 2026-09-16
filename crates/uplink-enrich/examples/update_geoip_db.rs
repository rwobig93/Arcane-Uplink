//! Monthly auto-update entry point for the bundled DB-IP Lite database.
//! Invoked via `cargo run -p uplink-enrich --example update_geoip_db` by
//! `scripts/update-geoip-db.ps1`/`.sh` (see `CONTRIBUTING.md` "Scripts" for
//! why this isn't a `cargo xtask` subcommand: it's specific to this crate's
//! data, not a whole-workspace build/test/lint/dev command).
//!
//! Usage: `update_geoip_db [dest-dir]` (defaults to `assets/geoip/` relative
//! to the workspace root). Downloads to a temp file, verifies (size + mmdb
//! open test), then atomically swaps it into place - see
//! `crates/uplink-enrich/src/updater.rs` for the actual logic this just
//! drives.
//!
//! This only ever fetches DB-IP Lite (CC BY 4.0, safe to auto-update). It
//! never touches GeoLite2: that path requires a user-supplied license key
//! and is triggered from the app itself (see `Updater::update_geolite2`),
//! not this unattended job.

use std::path::PathBuf;

use uplink_enrich::{DbIpEdition, Updater};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dest_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_dest_dir);
    std::fs::create_dir_all(&dest_dir)?;

    let year_month = time::OffsetDateTime::now_utc()
        .format(time::macros::format_description!("[year]-[month]"))?;

    let updater = Updater::new();

    println!(
        "Fetching DB-IP City Lite ({year_month}) into {}",
        dest_dir.display()
    );
    updater
        .update_dbip(
            DbIpEdition::City,
            &year_month,
            &dest_dir.join("dbip-city-lite.mmdb"),
        )
        .await?;

    println!(
        "Fetching DB-IP ASN Lite ({year_month}) into {}",
        dest_dir.display()
    );
    updater
        .update_dbip(
            DbIpEdition::Asn,
            &year_month,
            &dest_dir.join("dbip-asn-lite.mmdb"),
        )
        .await?;

    println!("GeoIP databases updated successfully.");
    Ok(())
}

/// `assets/geoip/` relative to the workspace root, derived from this crate's
/// manifest directory (`<repo>/crates/uplink-enrich`) so the example works
/// regardless of the caller's current working directory.
fn default_dest_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent() // crates/
        .and_then(std::path::Path::parent) // <repo>/
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    repo_root.join("assets/geoip")
}
