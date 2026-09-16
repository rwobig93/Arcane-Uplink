# Test fixtures

These `.mmdb` files are **not** the real bundled DB-IP Lite database - they
are MaxMind's own tiny test-data fixtures, used here purely to exercise
`maxminddb::Reader` decoding against a real (but minimal) MaxMind-DB-format
file, without any network access or large binary checked into this repo.

| File | Size | Source |
|---|---|---|
| `GeoIP2-City-Test.mmdb` | ~22 KB | `https://github.com/maxmind/MaxMind-DB/blob/main/test-data/GeoIP2-City-Test.mmdb` |
| `GeoLite2-ASN-Test.mmdb` | ~12 KB | `https://github.com/maxmind/MaxMind-DB/blob/main/test-data/GeoLite2-ASN-Test.mmdb` |

License: the `maxmind/MaxMind-DB` repository (including `test-data/`) is dual
licensed `MIT OR Apache-2.0`.

## Regenerating

```sh
curl -L -o GeoIP2-City-Test.mmdb \
  https://raw.githubusercontent.com/maxmind/MaxMind-DB/main/test-data/GeoIP2-City-Test.mmdb
curl -L -o GeoLite2-ASN-Test.mmdb \
  https://raw.githubusercontent.com/maxmind/MaxMind-DB/main/test-data/GeoLite2-ASN-Test.mmdb
```

## Known test vectors

- `GeoIP2-City-Test.mmdb`, IP `89.160.20.112` -> `country.iso_code == "SE"`.
- `GeoLite2-ASN-Test.mmdb`, IP `1.128.0.123` -> `autonomous_system_number ==
  1221`, `autonomous_system_organization == "Telstra Pty Ltd"`.

These are used verbatim in `src/geoip.rs`'s and `src/service.rs`'s unit
tests, and match the upstream `maxminddb` crate's own test suite.
