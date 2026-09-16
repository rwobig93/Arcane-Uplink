-- Migration 0006: persist endpoint geo, ASN and hop last RTT (item 2-15).
--
-- 2-14 added RemoteEndpoint.geo/asn, HopEnrichment.lat/lon/city and
-- HopStat.last_rtt_ms to the proto and fills them live, but the store had
-- no columns for them, so persisted flow rollups and probe run hops read
-- back None even when the live topic carried real values.
--
-- Column vs JSON, per 0003's rule: columns for anything the UI filters,
-- sorts or charts on, JSON for the rest.
--   - network_flows_1m.remote_country_code / remote_asn: columns - country
--     and ASN number are sortable/filterable endpoint attributes
--     (EndpointsTable's country/ASN columns).
--   - network_flows_1m.remote_enrichment_json: city, ASN org name and the
--     lat/lon coordinates - rendered (map position, tooltip) but never
--     filtered, sorted or charted on their own, so they stay opaque JSON
--     the same way hop rDNS/AS name/country already do for `hops`.
--   - hops.last_rtt_ms: column, alongside the existing rtt_min/avg/max and
--     jitter columns (mtr-style "Last" column).
--   - HopEnrichment's new lat/lon/city are NOT given hops columns: they
--     already round-trip through the existing `hops.details_json` blob
--     (see 0003's EnrichmentDetails), which this migration does not touch.
--
-- Unknown values are NULL, never 0.

ALTER TABLE network_flows_1m ADD COLUMN remote_country_code TEXT;
ALTER TABLE network_flows_1m ADD COLUMN remote_asn INTEGER;
ALTER TABLE network_flows_1m ADD COLUMN remote_enrichment_json TEXT;

ALTER TABLE hops ADD COLUMN last_rtt_ms REAL;
