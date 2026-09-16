# GeoIP database location

This directory is the chosen runtime location for the bundled DB-IP Lite
`.mmdb` files consumed by `uplink-enrich` (`crates/uplink-enrich/src/geoip.rs`):

- `assets/geoip/dbip-city-lite.mmdb` - DB-IP City Lite (country + city).
- `assets/geoip/dbip-asn-lite.mmdb` - DB-IP ASN Lite.

**Neither file is committed to this repository.** They are ~20-70 MB each,
updated monthly, and licensed CC BY 4.0 (attribution required - see
`DBIP_ATTRIBUTION_TEXT`/`DBIP_ATTRIBUTION_HTML` in
`crates/uplink-enrich/src/geoip.rs`, which item 1-5 surfaces on the About
page). They are fetched into this directory at first run / release build
time by `crates/uplink-enrich/src/updater.rs` (`Updater::update_dbip`, driven
by `scripts/update-geoip-db.ps1`/`.sh`), and refreshed monthly by the same
path. `.gitignore` excludes `*.mmdb` under this directory so a local/CI run
of the updater never accidentally gets committed.

An optional user-supplied MaxMind GeoLite2 database (fetched via
`Updater::update_geolite2` using the user's own license key) must be written
somewhere **outside** this repository/release artifact entirely (e.g. the
app's per-user data directory) - GeoLite2's EULA forbids redistribution, so
it must never land under `assets/` or any other path that ships with the app.

Small (<25 KB) `.mmdb` test fixtures used by `uplink-enrich`'s unit tests
live separately at `crates/uplink-enrich/tests/fixtures/` and are checked in
(see `SOURCES.md` there) - they are not real GeoIP data.
