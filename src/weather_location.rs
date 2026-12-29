//! One Windows position per automatic weather refresh. Call only on a worker.
use windows::{
    Devices::Geolocation::Geolocator,
    Foundation::TimeSpan,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

pub(crate) fn current() -> Option<(f64, f64)> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok()?;
    let position = read_position();
    // All WinRT objects are dropped before leaving the apartment.
    unsafe { RoUninitialize() };
    position
}

fn read_position() -> Option<(f64, f64)> {
    let locator = Geolocator::new().ok()?;
    let age = TimeSpan::from(std::time::Duration::from_secs(300));
    let timeout = TimeSpan::from(std::time::Duration::from_secs(10));
    let fix = locator.GetGeopositionAsyncWithAgeAndTimeout(age, timeout).ok()?.get().ok()?;
    let point = fix.Coordinate().ok()?.Point().ok()?.Position().ok()?;
    approximate(point.Latitude, point.Longitude)
}

// Keep precise device coordinates out of forecast URLs and application state.
fn approximate(lat: f64, lon: f64) -> Option<(f64, f64)> {
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let round = |v: f64| (v * 100.0).round() / 100.0;
    Some((round(lat), round(lon)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Reads the Windows device location without logging or transmitting it"]
    fn weather_position_live() {
        assert!(current().is_some(), "No Windows location available");
    }

    #[test]
    fn weather_coordinates_are_validated_before_rounding() {
        assert_eq!(approximate(30.2741, -97.7431), Some((30.27, -97.74)));
        assert_eq!(approximate(0., 0.), Some((0., 0.)));
        assert_eq!(approximate(90.001, 0.), None);
        assert_eq!(approximate(0., -180.001), None);
        assert_eq!(approximate(f64::NAN, 0.), None);
    }
}
