# GeoIP database location

This directory is the chosen runtime location for the bundled DB-IP Lite
`.mmdb` files consumed by `uplink-enrich` (`crates/uplink-enrich/src/geoip.rs`):

- `assets/geoip/dbip-city-lite-<version>.mmdb` - DB-IP City Lite (country + city).
- `assets/geoip/dbip-asn-lite-<version>.mmdb` - DB-IP ASN Lite.

**Neither file is committed to this repository.** They are ~20-70 MB each,
updated monthly, and licensed CC BY 4.0 (attribution required - see
`DBIP_ATTRIBUTION_TEXT`/`DBIP_ATTRIBUTION_HTML` in
`crates/uplink-enrich/src/geoip.rs`, which the About
page surfaces). They are fetched on demand (never at agent startup) by `crates/uplink-enrich/src/updater.rs` (`Updater::update_dbip`, driven
by `scripts/update-geoip-db.ps1`/`.sh`), and refreshed monthly by the same
path. `.gitignore` excludes `*.mmdb` under this directory so a local/CI run
of the updater never accidentally gets committed.

At runtime the agent memory-maps the newest
`<data root>/geoip/dbip-city-lite-<version>.mmdb` and
`<data root>/geoip/dbip-asn-lite-<version>.mmdb` that open
(`%ProgramData%\ArcaneUplink\geoip` on Windows, `/var/lib/arcane-uplink/geoip`
on Linux as a service, or `geoip/` under the `--data-dir` /
`ARCANE_UPLINK_DATA_DIR` directory). Unversioned `dbip-city-lite.mmdb` /
`dbip-asn-lite.mmdb` files from earlier releases still load until a versioned
install supersedes them. Every install adds a new version and older versions
are deleted once the agent has switched, because a mapped file must never be
overwritten in place. When a database is absent the agent logs one
`geoip databases not installed` warning at startup and country and ASN stay
unknown until its provisioner (`crates/uplink-agent/src/runtime/geoip_provisioner.rs`)
downloads them. Install them by hand with
`scripts/update-geoip-db.ps1|sh [--data-dir <dir> | <dest-dir>]`, which by
default writes to the agent's `geoip` directory.

An optional user-supplied MaxMind GeoLite2 database (fetched via
`Updater::update_geolite2` using the user's own license key) must be written
somewhere **outside** this repository/release artifact entirely (e.g. the
app's per-user data directory) - GeoLite2's EULA forbids redistribution, so
it must never land under `assets/` or any other path that ships with the app.

Small (<25 KB) `.mmdb` test fixtures used by `uplink-enrich`'s unit tests
live separately at `crates/uplink-enrich/tests/fixtures/` and are checked in
(see `SOURCES.md` there) - they are not real GeoIP data.
