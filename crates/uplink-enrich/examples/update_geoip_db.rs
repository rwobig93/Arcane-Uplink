//! Monthly auto-update entry point for the bundled DB-IP Lite database.
//! Invoked via `cargo run -p uplink-enrich --example update_geoip_db` by
//! `scripts/update-geoip-db.ps1`/`.sh` (see `CONTRIBUTING.md` "Scripts" for
//! why this isn't a `cargo xtask` subcommand: it's specific to this crate's
//! data, not a whole-workspace build/test/lint/dev command).
//!
//! Usage: `update_geoip_db [--data-dir <dir> | <dest-dir>]`. Defaults to the
//! agent's `geoip` directory (`$ARCANE_UPLINK_DATA_DIR/geoip`, else the
//! service data root); `--data-dir` writes to `<dir>/geoip`. Downloads to a temp file, verifies (size + mmdb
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dest_dir = match args.as_slice() {
        [flag, dir, ..] if flag == "--data-dir" => PathBuf::from(dir).join("geoip"),
        [dir, ..] => PathBuf::from(dir),
        [] => default_dest_dir(),
    };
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

/// The agent's `geoip` directory: `$ARCANE_UPLINK_DATA_DIR/geoip` when set,
/// otherwise the privileged service data root.
fn default_dest_dir() -> PathBuf {
    let root = std::env::var_os("ARCANE_UPLINK_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_data_root);
    root.join("geoip")
}

fn default_data_root() -> PathBuf {
    if cfg!(windows) {
        let program_data =
            std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(program_data).join("ArcaneUplink")
    } else {
        PathBuf::from("/var/lib/arcane-uplink")
    }
}
