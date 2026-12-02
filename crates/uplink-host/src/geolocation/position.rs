use serde::Serialize;

use super::LocationError;

/// A validated position fix. Serialised as `{ lat, lon, accuracyM }`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub lat: f64,
    pub lon: f64,
    /// Horizontal accuracy radius in metres, when the OS reports a usable one.
    pub accuracy_m: Option<f64>,
}

impl Position {
    /// Validates raw OS output: finite lat in -90..=90 and lon in
    /// -180..=180, otherwise [`LocationError::Failed`] (never a silent 0,0).
    /// A non-finite or negative accuracy is dropped rather than failing the
    /// fix.
    pub fn from_raw(lat: f64, lon: f64, accuracy_m: f64) -> Result<Self, LocationError> {
        let lat_ok = lat.is_finite() && (-90.0..=90.0).contains(&lat);
        let lon_ok = lon.is_finite() && (-180.0..=180.0).contains(&lon);
        if !lat_ok || !lon_ok {
            return Err(LocationError::failed(format!(
                "the OS location service returned an invalid position ({lat}, {lon})"
            )));
        }
        let accuracy_m = (accuracy_m.is_finite() && accuracy_m >= 0.0).then_some(accuracy_m);
        Ok(Self {
            lat,
            lon,
            accuracy_m,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_in_range_values_including_bounds() {
        let p = Position::from_raw(51.5, -0.12, 25.0).unwrap();
        assert_eq!(
            p,
            Position {
                lat: 51.5,
                lon: -0.12,
                accuracy_m: Some(25.0)
            }
        );
        assert!(Position::from_raw(90.0, 180.0, 1.0).is_ok());
        assert!(Position::from_raw(-90.0, -180.0, 1.0).is_ok());
    }

    #[test]
    fn rejects_out_of_range_or_non_finite_coordinates() {
        for (lat, lon) in [
            (90.1, 0.0),
            (-90.1, 0.0),
            (0.0, 180.1),
            (0.0, -180.1),
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
        ] {
            assert!(
                matches!(
                    Position::from_raw(lat, lon, 1.0),
                    Err(LocationError::Failed { .. })
                ),
                "{lat},{lon} should be rejected"
            );
        }
    }

    #[test]
    fn drops_unusable_accuracy() {
        assert_eq!(Position::from_raw(1.0, 2.0, -1.0).unwrap().accuracy_m, None);
        assert_eq!(
            Position::from_raw(1.0, 2.0, f64::NAN).unwrap().accuracy_m,
            None
        );
    }

    #[test]
    fn serialises_camel_case() {
        let json = serde_json::to_value(Position::from_raw(1.0, 2.0, 3.0).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "lat": 1.0, "lon": 2.0, "accuracyM": 3.0 })
        );
    }
}
