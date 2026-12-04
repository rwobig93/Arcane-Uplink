//! Home location input: the OS position lookup and manual coordinate entry.
//!
//! The position comes from the native OS location service (`uplink_host::geolocation`); there is
//! deliberately no IP-geolocation fallback.

use uplink_host::geolocation::{DeviceLocator, LocationError, Platform};

use crate::config::HomeLocation;

/// User-facing text for a failed position lookup. Every recoverable kind points at manual entry.
pub fn location_error_message(error: &LocationError) -> String {
    match error {
        LocationError::PermissionDenied {
            platform: Platform::Windows,
        } => "Windows denied location access. Open Settings > Privacy & security > Location, turn \
              on \"Let apps access your location\" and \"Let desktop apps access your location\", \
              then try again - or enter coordinates manually below."
            .to_owned(),
        LocationError::PermissionDenied { .. } => "Location access was denied. Allow this app in \
              your desktop's location settings (GeoClue), then try again - or enter coordinates \
              manually below."
            .to_owned(),
        LocationError::ServicesOff {
            platform: Platform::Windows,
        } => "Location services are turned off. Turn on Settings > Privacy & security > Location \
              > \"Location services\", then try again - or enter coordinates manually below."
            .to_owned(),
        LocationError::ServicesOff { .. } => "Location services are turned off. Turn them on in \
              your desktop's privacy settings (e.g. GNOME Settings > Privacy > Location \
              Services), then try again - or enter coordinates manually below."
            .to_owned(),
        LocationError::Timeout { seconds } => format!(
            "Timed out after {seconds}s waiting for your position. Try again, or enter \
             coordinates manually below."
        ),
        LocationError::Unsupported { detail } => format!(
            "Current location is not available on this system: {detail} Enter coordinates \
             manually below."
        ),
        LocationError::Failed { detail } => {
            format!("Could not determine your current position: {detail}")
        }
    }
}

/// Asks the OS for the current position.
pub async fn resolve_current_location() -> Result<HomeLocation, String> {
    let locator = DeviceLocator::with_ui_thread(crate::platform::ui_thread::handle());
    locator
        .locate()
        .await
        .map(|position| HomeLocation {
            lat: position.lat,
            lon: position.lon,
        })
        .map_err(|error| location_error_message(&error))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CoordinateErrors {
    pub lat: Option<String>,
    pub lon: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CoordinateParse {
    Ok(HomeLocation),
    Invalid(CoordinateErrors),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AxisKind {
    Lat,
    Lon,
}

/// One coordinate axis as written: optional hemisphere letter before or after, optional sign,
/// degrees, optional minutes, optional seconds. Symbol variants and interior whitespace are
/// tolerated, so `47°36'22.3"N`, `47d36m22.3sN` and `47° 36' 22.3" N` all scan to the same shape.
#[derive(Debug, Default)]
struct Axis {
    hem_before: Option<char>,
    sign: Option<char>,
    degrees: f64,
    minutes: Option<f64>,
    seconds: Option<f64>,
    hem_after: Option<char>,
}

struct Scanner<'a> {
    chars: &'a [char],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.pos += 1;
        }
    }

    fn hemisphere(&mut self) -> Option<char> {
        let c = self.peek()?.to_ascii_uppercase();
        "NSEW".contains(c).then(|| {
            self.pos += 1;
            c
        })
    }

    fn sign(&mut self) -> Option<char> {
        let c = self.peek().filter(|c| matches!(c, '+' | '-'))?;
        self.pos += 1;
        Some(c)
    }

    /// `\d+(\.\d*)?` or `\.\d+`.
    fn number(&mut self) -> Option<f64> {
        let start = self.pos;
        let mut p = start;
        let digits = |p: &mut usize| {
            let from = *p;
            while self.chars.get(*p).is_some_and(char::is_ascii_digit) {
                *p += 1;
            }
            *p - from
        };
        let whole = digits(&mut p);
        if self.chars.get(p) == Some(&'.') {
            p += 1;
            let fraction = digits(&mut p);
            if whole == 0 && fraction == 0 {
                return None;
            }
        } else if whole == 0 {
            return None;
        }
        let text: String = self.chars[start..p].iter().collect();
        let value = text.parse().ok()?;
        self.pos = p;
        Some(value)
    }

    fn degree_symbol(&mut self) {
        if matches!(self.peek(), Some('°' | 'd' | 'D')) {
            self.pos += 1;
        }
    }

    fn minute_symbol(&mut self) -> bool {
        if matches!(self.peek(), Some('\'' | '′' | 'm' | 'M')) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn second_symbol(&mut self) -> bool {
        match self.peek() {
            Some('"' | '″' | 's' | 'S') => {
                self.pos += 1;
                true
            }
            Some('\'') if self.chars.get(self.pos + 1) == Some(&'\'') => {
                self.pos += 2;
                true
            }
            _ => false,
        }
    }

    /// Runs `attempt`, restoring the position when it returns `None`.
    fn attempt<T>(&mut self, attempt: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let saved = self.pos;
        let result = attempt(self);
        if result.is_none() {
            self.pos = saved;
        }
        result
    }

    fn axis(&mut self) -> Option<Axis> {
        self.skip_space();
        let hem_before = self.hemisphere();
        self.skip_space();
        let sign = self.sign();
        self.skip_space();
        let degrees = self.number()?;
        self.skip_space();
        self.degree_symbol();

        let mut minutes = None;
        let mut seconds = None;
        if let Some((m, s)) = self.attempt(|this| {
            this.skip_space();
            let m = this.number()?;
            this.skip_space();
            if !this.minute_symbol() {
                return None;
            }
            let s = this.attempt(|this| {
                this.skip_space();
                let s = this.number()?;
                this.skip_space();
                this.second_symbol().then_some(s)
            });
            Some((m, s))
        }) {
            minutes = Some(m);
            seconds = s;
        }

        self.skip_space();
        let hem_after = self.hemisphere();
        self.skip_space();
        Some(Axis {
            hem_before,
            sign,
            degrees,
            minutes,
            seconds,
            hem_after,
        })
    }
}

/// DMS strings are usually copied as one string holding both axes. A user pasting that into the
/// latitude box with the longitude box empty gets the trailing value used as the longitude.
fn try_split_pair(lat_text: &str) -> Option<(String, String)> {
    let trimmed = lat_text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut scanner = Scanner {
        chars: &chars,
        pos: 0,
    };
    scanner.axis()?;
    let first: String = chars[..scanner.pos].iter().collect();
    let rest: String = chars[scanner.pos..]
        .iter()
        .collect::<String>()
        .trim_start_matches(|c: char| c == ',' || c.is_whitespace())
        .trim()
        .to_owned();
    if rest.is_empty() {
        return None;
    }
    Some((first.trim().to_owned(), rest))
}

fn parse_axis_value(text: &str, kind: AxisKind, label: &str, limit: f64) -> Result<f64, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} is required."));
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let mut scanner = Scanner {
        chars: &chars,
        pos: 0,
    };
    let example = if kind == AxisKind::Lat {
        "47.6062 or 47 36.37 N"
    } else {
        "-122.3321 or 122 19.93 W"
    };
    let unparseable = || format!("{label} is not valid. Examples: {example}.");
    let axis = scanner.axis().ok_or_else(unparseable)?;
    if scanner.pos != chars.len() {
        return Err(unparseable());
    }

    if axis.hem_before.is_some() && axis.hem_after.is_some() {
        return Err(unparseable());
    }
    let hemisphere = axis.hem_before.or(axis.hem_after);
    if hemisphere.is_some() && axis.sign.is_some() {
        return Err(format!(
            "{label} cannot have both a sign and a hemisphere letter."
        ));
    }
    if let Some(hemisphere) = hemisphere {
        let allowed = if kind == AxisKind::Lat { "NS" } else { "EW" };
        if !allowed.contains(hemisphere) {
            return Err(if kind == AxisKind::Lat {
                format!("{label}'s hemisphere letter must be N or S.")
            } else {
                format!("{label}'s hemisphere letter must be E or W.")
            });
        }
    }

    let minutes = axis.minutes.unwrap_or(0.0);
    if axis.minutes.is_some() && !(0.0..60.0).contains(&minutes) {
        return Err(format!("{label} minutes must be at least 0 and under 60."));
    }
    let seconds = axis.seconds.unwrap_or(0.0);
    if axis.seconds.is_some() && !(0.0..60.0).contains(&seconds) {
        return Err(format!("{label} seconds must be at least 0 and under 60."));
    }

    let magnitude = axis.degrees + minutes / 60.0 + seconds / 3600.0;
    let negative = axis.sign == Some('-') || matches!(hemisphere, Some('S' | 'W'));
    let value = if negative { -magnitude } else { magnitude };
    if value < -limit || value > limit {
        return Err(format!("{label} must be between -{limit} and {limit}."));
    }
    Ok(value)
}

/// Validates manual entry against one grammar covering decimal degrees (`47.6062`), degrees and
/// decimal minutes (`47° 36.372' N`) and degrees-minutes-seconds (`47°36'22.3"N`); latitude
/// -90..90, longitude -180..180, bounds inclusive. A hemisphere letter and a sign are mutually
/// exclusive; N/S is only valid on latitude, E/W only on longitude.
pub fn parse_coordinates(lat_text: &str, lon_text: &str) -> CoordinateParse {
    let (mut lat_source, mut lon_source) = (lat_text.to_owned(), lon_text.to_owned());
    if lon_text.trim().is_empty() {
        if let Some((lat, lon)) = try_split_pair(lat_text) {
            (lat_source, lon_source) = (lat, lon);
        }
    }

    let lat = parse_axis_value(&lat_source, AxisKind::Lat, "Latitude", 90.0);
    let lon = parse_axis_value(&lon_source, AxisKind::Lon, "Longitude", 180.0);
    match (lat, lon) {
        (Ok(lat), Ok(lon)) => CoordinateParse::Ok(HomeLocation { lat, lon }),
        (lat, lon) => CoordinateParse::Invalid(CoordinateErrors {
            lat: lat.err(),
            lon: lon.err(),
        }),
    }
}

const PAIR_REQUIRED: &str = "Enter latitude and longitude separated by a comma";

/// Parses one field holding both axes, such as a pasted `27.4473, -41.8462`. Extra spaces and a
/// leading or trailing comma are tolerated; the error is a single message ready to display.
pub fn parse_pair(text: &str) -> Result<HomeLocation, String> {
    let cleaned = text
        .trim()
        .trim_matches(',')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    match parse_coordinates(&cleaned, "") {
        CoordinateParse::Ok(location) => Ok(location),
        CoordinateParse::Invalid(errors) => match (errors.lat, errors.lon) {
            (None, Some(_)) | (Some(_), Some(_)) if cleaned.is_empty() => {
                Err(PAIR_REQUIRED.to_owned())
            }
            (None, Some(_)) if try_split_pair(&cleaned).is_none() => Err(PAIR_REQUIRED.to_owned()),
            (lat, lon) => Err(lat.into_iter().chain(lon).collect::<Vec<_>>().join(" ")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pair_reads_long_decimal_pairs() {
        let location = parse_pair("27.447333927417166, -41.846271370591765").expect("pair");
        close(location, 27.447334, -41.846271);
        close(parse_pair("27.4,-41.8").expect("tight"), 27.4, -41.8);
        close(
            parse_pair(" , 27.4 ,   -41.8 ,").expect("commas"),
            27.4,
            -41.8,
        );
    }

    #[test]
    fn parse_pair_rejects_out_of_range_and_single_values() {
        assert!(parse_pair("91, 10").unwrap_err().contains("Latitude"));
        assert!(parse_pair("10, 181").unwrap_err().contains("Longitude"));
        assert_eq!(parse_pair("27.4").unwrap_err(), PAIR_REQUIRED);
        assert_eq!(parse_pair("").unwrap_err(), PAIR_REQUIRED);
    }

    #[test]
    fn parse_pair_reads_dms_pairs() {
        let location = parse_pair("47°36'22.3\"N 122°19'55.6\"W").expect("dms");
        close(location, 47.6062, -122.3321);
    }

    fn ok(lat: &str, lon: &str) -> HomeLocation {
        match parse_coordinates(lat, lon) {
            CoordinateParse::Ok(location) => location,
            CoordinateParse::Invalid(errors) => {
                panic!("expected {lat:?}, {lon:?} to parse, got {errors:?}")
            }
        }
    }

    fn errors(lat: &str, lon: &str) -> CoordinateErrors {
        match parse_coordinates(lat, lon) {
            CoordinateParse::Invalid(errors) => errors,
            CoordinateParse::Ok(location) => {
                panic!("expected {lat:?}, {lon:?} to fail, got {location:?}")
            }
        }
    }

    fn close(location: HomeLocation, lat: f64, lon: f64) {
        assert!((location.lat - lat).abs() < 1e-3, "{location:?}");
        assert!((location.lon - lon).abs() < 1e-3, "{location:?}");
    }

    fn lat_error(text: &str) -> CoordinateErrors {
        CoordinateErrors {
            lat: Some(text.to_owned()),
            lon: None,
        }
    }

    fn lon_error(text: &str) -> CoordinateErrors {
        CoordinateErrors {
            lat: None,
            lon: Some(text.to_owned()),
        }
    }

    const LAT_UNPARSEABLE: &str = "Latitude is not valid. Examples: 47.6062 or 47 36.37 N.";

    #[test]
    fn location_errors_map_to_their_messages() {
        let cases = [
            (
                LocationError::PermissionDenied {
                    platform: Platform::Windows,
                },
                "Let desktop apps access your location",
            ),
            (
                LocationError::PermissionDenied {
                    platform: Platform::Linux,
                },
                "GeoClue",
            ),
            (
                LocationError::ServicesOff {
                    platform: Platform::Windows,
                },
                "\"Location services\"",
            ),
            (
                LocationError::ServicesOff {
                    platform: Platform::Linux,
                },
                "GNOME",
            ),
            (
                LocationError::Timeout { seconds: 15 },
                "Timed out after 15s",
            ),
            (
                LocationError::Unsupported {
                    detail: "GeoClue2 is not installed or not running on this system.".into(),
                },
                "not available on this system: GeoClue2 is not installed",
            ),
            (
                LocationError::Failed {
                    detail: "boom".into(),
                },
                "Could not determine your current position: boom",
            ),
        ];
        for (error, expected) in cases {
            let message = location_error_message(&error);
            assert!(message.contains(expected), "{message}");
            if !matches!(error, LocationError::Failed { .. }) {
                assert!(message.contains("manually"), "{message}");
            }
        }
    }

    #[test]
    fn accepts_in_range_decimal_degrees_including_the_bounds() {
        assert_eq!(
            ok(" 51.5 ", "-0.12"),
            HomeLocation {
                lat: 51.5,
                lon: -0.12
            }
        );
        assert_eq!(
            ok("90", "180"),
            HomeLocation {
                lat: 90.0,
                lon: 180.0
            }
        );
        assert_eq!(
            ok("-90", "-180"),
            HomeLocation {
                lat: -90.0,
                lon: -180.0
            }
        );
        assert_eq!(ok("+.5", "7."), HomeLocation { lat: 0.5, lon: 7.0 });
    }

    #[test]
    fn rejects_latitude_outside_range() {
        for text in ["90.0001", "-91"] {
            assert_eq!(
                errors(text, "0"),
                lat_error("Latitude must be between -90 and 90.")
            );
        }
    }

    #[test]
    fn rejects_longitude_outside_range() {
        for text in ["180.5", "-181"] {
            assert_eq!(
                errors("0", text),
                lon_error("Longitude must be between -180 and 180.")
            );
        }
    }

    #[test]
    fn rejects_empty_and_non_decimal_input_for_each_axis_independently() {
        assert_eq!(
            errors("", "abc"),
            CoordinateErrors {
                lat: Some("Latitude is required.".into()),
                lon: Some("Longitude is not valid. Examples: -122.3321 or 122 19.93 W.".into()),
            }
        );
        for bad in ["1e2", "0x10", "Infinity", "NaN", "1,5", "--1", "banana"] {
            assert_eq!(errors(bad, "0"), lat_error(LAT_UNPARSEABLE), "{bad}");
        }
    }

    #[test]
    fn parses_degrees_decimal_minutes() {
        close(ok("47° 36.372' N", "122° 19.926' W"), 47.6062, -122.3321);
        close(ok("47° 36.372' S", "122° 19.926' E"), -47.6062, 122.3321);
    }

    #[test]
    fn parses_degrees_minutes_seconds() {
        close(ok("47°36'22.3\"N", "122°19'55.6\"W"), 47.6062, -122.3321);
        close(ok("47°36'22.3\"S", "122°19'55.6\"E"), -47.6062, 122.3321);
    }

    #[test]
    fn treats_symbol_and_spacing_variants_as_equal() {
        let variants = [
            "47°36'22.3\"N",
            "47° 36' 22.3\" N",
            "47d36m22.3sN",
            "47°36′22.3″N",
            "47°36' 22.3''N",
            "N47°36'22.3\"",
        ];
        for text in variants {
            close(ok(text, "0"), 47.6062, 0.0);
        }
    }

    #[test]
    fn accepts_the_hemisphere_letter_before_or_after_the_number() {
        close(ok("N47.6062", "W122.3321"), 47.6062, -122.3321);
        close(ok("47.6062N", "122.3321W"), 47.6062, -122.3321);
    }

    #[test]
    fn splits_a_pair_pasted_into_the_latitude_field() {
        assert_eq!(
            ok("47.6062, -122.3321", ""),
            HomeLocation {
                lat: 47.6062,
                lon: -122.3321
            }
        );
        close(ok("47° 36.372' N, 122° 19.926' W", ""), 47.6062, -122.3321);
        close(ok("47°36'22.3\"N 122°19'55.6\"W", ""), 47.6062, -122.3321);
    }

    #[test]
    fn does_not_split_a_pair_when_longitude_already_has_a_value() {
        assert!(matches!(
            parse_coordinates("47.6062, -122.3321", "5"),
            CoordinateParse::Invalid(_)
        ));
    }

    #[test]
    fn rejects_a_sign_and_a_hemisphere_letter_together() {
        assert_eq!(
            errors("-47° N", "0"),
            lat_error("Latitude cannot have both a sign and a hemisphere letter.")
        );
    }

    #[test]
    fn rejects_wrong_axis_hemisphere_letters() {
        assert_eq!(
            errors("0", "122° 19.926' N"),
            lon_error("Longitude's hemisphere letter must be E or W.")
        );
        assert_eq!(
            errors("47° 36.372' E", "0"),
            lat_error("Latitude's hemisphere letter must be N or S.")
        );
    }

    #[test]
    fn rejects_minutes_or_seconds_of_sixty() {
        assert_eq!(
            errors("47° 60.0' N", "0"),
            lat_error("Latitude minutes must be at least 0 and under 60.")
        );
        assert_eq!(
            errors("47°36'60\"N", "0"),
            lat_error("Latitude seconds must be at least 0 and under 60.")
        );
    }

    #[test]
    fn rejects_out_of_range_dms_like_out_of_range_decimal() {
        assert_eq!(
            errors("90°6'0\"N", "0"),
            lat_error("Latitude must be between -90 and 90.")
        );
    }
}
