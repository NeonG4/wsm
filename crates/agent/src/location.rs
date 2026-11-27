//! Where is this workstation?
//!
//! - Windows: the Windows location service (Wi-Fi based; needs Location turned on in
//!   Settings → Privacy & security → Location, including "Let desktop apps access your location").
//!   If that's unavailable, falls back to the IP lookup below.
//! - macOS / Linux: command-line programs can't easily use the system location service, so these
//!   use an approximate (city-level) location from the public IP address, via ipapi.co.

use std::time::Duration;

use serde::Deserialize;
use wsm_protocol::{Location, now_ms};

/// Blocking: a few seconds at most.
pub fn locate() -> Result<Location, String> {
    #[cfg(windows)]
    match os::locate() {
        Ok(location) => return Ok(location),
        Err(e) => tracing::info!("Windows location unavailable ({e}); using IP lookup"),
    }
    by_ip()
}

#[derive(Deserialize)]
struct IpApi {
    latitude: Option<f64>,
    longitude: Option<f64>,
    city: Option<String>,
    region: Option<String>,
    country_name: Option<String>,
    #[serde(default)]
    error: bool,
    reason: Option<String>,
}

fn place(city: Option<String>, region: Option<String>, country: Option<String>) -> Option<String> {
    let parts: Vec<String> = [city, region, country].into_iter().flatten().filter(|s| !s.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Approximate location from the public IP address.
fn by_ip() -> Result<Location, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let answer: IpApi = runtime.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .user_agent("workstation-manager")
            .build()
            .map_err(|e| e.to_string())?;
        client
            .get("https://ipapi.co/json/")
            .send()
            .await
            .map_err(|e| format!("couldn't reach the location lookup: {e}"))?
            .json::<IpApi>()
            .await
            .map_err(|e| format!("unexpected answer from the location lookup: {e}"))
    })?;
    if answer.error {
        return Err(format!("location lookup failed: {}", answer.reason.unwrap_or_default()));
    }
    let (Some(latitude), Some(longitude)) = (answer.latitude, answer.longitude) else {
        return Err("the location lookup didn't return coordinates".into());
    };
    Ok(Location {
        latitude,
        longitude,
        // City-level guess.
        accuracy_m: Some(5_000.0),
        source: "ip".into(),
        place: place(answer.city, answer.region, answer.country_name),
        timestamp_ms: now_ms(),
    })
}

#[cfg(windows)]
mod os {
    use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy};

    use super::*;

    pub fn locate() -> Result<Location, String> {
        let access = Geolocator::RequestAccessAsync()
            .and_then(|op| op.join())
            .map_err(|e| e.message().to_string())?;
        if access != GeolocationAccessStatus::Allowed {
            return Err("location access is off in Windows privacy settings".into());
        }
        let locator = Geolocator::new().map_err(|e| e.message().to_string())?;
        let _ = locator.SetDesiredAccuracy(PositionAccuracy::High);
        let position = locator
            .GetGeopositionAsync()
            .and_then(|op| op.join())
            .map_err(|e| e.message().to_string())?;
        let coordinate = position.Coordinate().map_err(|e| e.message().to_string())?;
        let point = coordinate
            .Point()
            .and_then(|p| p.Position())
            .map_err(|e| e.message().to_string())?;
        Ok(Location {
            latitude: point.Latitude,
            longitude: point.Longitude,
            accuracy_m: coordinate.Accuracy().ok(),
            source: "os".into(),
            place: None,
            timestamp_ms: now_ms(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_names_join_what_is_known() {
        assert_eq!(place(Some("Seattle".into()), Some("Washington".into()), None).as_deref(), Some("Seattle, Washington"));
        assert_eq!(place(None, Some(String::new()), None), None);
    }

    #[test]
    fn ipapi_errors_are_recognized() {
        let a: IpApi = serde_json::from_str(r#"{"error":true,"reason":"RateLimited"}"#).unwrap();
        assert!(a.error && a.reason.as_deref() == Some("RateLimited"));
    }
}
