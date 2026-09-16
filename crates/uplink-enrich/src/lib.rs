//! Enrichment service: attaches GeoIP (DB-IP Lite mmdb, CC BY 4.0), ASN and
//! reverse-DNS metadata to observed remote endpoints for the network
//! (2-4/2-5) and reachability (2-6) collectors.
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
//! - [`service`] - [`service::EnrichmentService`], the single public facade
//!   combining all of the above into one batch call.

pub mod bogon;
pub mod geoip;
pub mod rdns;
pub mod service;
pub mod updater;

pub use bogon::{classify, AddressClass};
pub use geoip::{GeoIpResolver, DBIP_ATTRIBUTION_HTML, DBIP_ATTRIBUTION_TEXT};
pub use rdns::{ReverseDnsConfig, ReverseDnsResolver};
pub use service::{EnrichmentResult, EnrichmentService};
pub use updater::{DbIpEdition, Updater};
