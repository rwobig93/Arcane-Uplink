//! Enrichment service: attaches GeoIP (DB-IP Lite mmdb, CC BY 4.0), ASN and
//! reverse-DNS metadata to observed remote endpoints for the network
//! and reachability collectors.
//!
//! - [`bogon`] - pure, no-lookup private/CGNAT/link-local/etc classification.
//!   Always checked first; only [`bogon::AddressClass::Public`] addresses are
//!   ever looked up.
//! - [`geoip`] - GeoIP/ASN lookup over local `.mmdb` files (bundled DB-IP
//!   Lite, or an optional user-supplied MaxMind GeoLite2 database).
//! - [`rdns`] - reverse-DNS (PTR) lookup with an LRU+TTL cache and rate
//!   limiting.
//! - [`updater`] - downloads and atomically installs the `.mmdb` files
//!   `geoip` reads.
//! - [`versioned`] - the `<name>-<version>.mmdb` files an install adds, so a
//!   memory-mapped database is never replaced in place.
//! - [`service`] - [`service::EnrichmentService`], the single public facade
//!   combining all of the above into one batch call.

pub mod bogon;
pub mod geoip;
pub mod rdns;
pub mod service;
pub mod updater;
pub mod versioned;

pub use bogon::{classify, AddressClass};
pub use geoip::{GeoIpDatabase, GeoIpResolver, DBIP_ATTRIBUTION_HTML, DBIP_ATTRIBUTION_TEXT};
pub use rdns::{ReverseDnsConfig, ReverseDnsResolver};
pub use service::{EnrichmentResult, EnrichmentService};
pub use updater::{DbIpEdition, Updater};
pub use versioned::VersionedDatabase;
