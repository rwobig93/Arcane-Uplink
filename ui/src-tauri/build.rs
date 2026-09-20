//! Declares the app's Access Control List at build time.
//!
//! A bare `tauri_build::build()` leaves the app without an ACL manifest, and
//! Tauri then lets **any** local window invoke **any** registered command -
//! capabilities only gate plugin commands in that mode. Passing an
//! `AppManifest` with our command list turns command checks on for our own
//! commands too (`has_app_acl` in the resolved ACL), so
//! `capabilities/default.json` and `capabilities/widgets.json` decide which
//! window labels may call what.
//!
//! Consequence: a command that no capability grants is refused everywhere.
//! See `src/commands.rs` for the list and how to add one.

// `src/commands.rs` is also a module of the library crate - see its docs.
include!("src/commands.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/commands.rs");

    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS));

    if let Err(error) = tauri_build::try_build(attributes) {
        // Mirrors `tauri_build::build()`'s reporting: anyhow's alternate
        // format keeps the cause chain, which a panic would flatten.
        println!("tauri-build failed: {error:#}");
        std::process::exit(1);
    }
}
