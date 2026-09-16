/**
 * DB-IP Lite attribution, mirrored verbatim from `uplink-enrich`'s
 * `DBIP_ATTRIBUTION_TEXT`/`DBIP_ATTRIBUTION_HTML` constants
 * (`crates/uplink-enrich/src/geoip.rs`, item 2-7's public API) so the About
 * screen satisfies the CC BY 4.0 licence's visible-attribution requirement.
 *
 * This crate is Rust-only and not reachable from the UI at build or run
 * time, so the string can't be imported directly - it's copied here instead.
 * `attribution.sync.test.ts` reads the Rust source file itself (not a
 * checked-in fixture copy) and fails if either constant drifts from what's
 * hand-copied below, so the two can't silently diverge.
 */
export const DBIP_ATTRIBUTION_TEXT = "IP Geolocation by DB-IP (https://db-ip.com), CC BY 4.0";

/** Link target for `DBIP_ATTRIBUTION_TEXT`, matching the `href` in the Rust
 * crate's `DBIP_ATTRIBUTION_HTML` constant. */
export const DBIP_ATTRIBUTION_URL = "https://db-ip.com";
