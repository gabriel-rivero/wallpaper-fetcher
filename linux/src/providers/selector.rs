// Brightness matching: from whichever provider's candidates won, pick one whose average luminance
// fits the desktop's light/dark mode (or the closest one, never failing the run over it).

use super::{WallpaperCandidate, WallpaperQuery};
use crate::http::FetchError;
use crate::image_ops::average_brightness;
use crate::logging::Logger;
use crate::theme::ThemeMode;

/// Bound on thumbnail checks so a worst-case run stays a handful of small requests.
const MAX_THUMBNAIL_CHECKS: usize = 6;

/// Whether a candidate's brightness counts as a match for `mode`.
pub fn matches_mode(mode: ThemeMode, brightness: f64, dark_max: i32, light_min: i32) -> bool {
    match mode {
        ThemeMode::Dark => brightness <= f64::from(dark_max),
        ThemeMode::Light => brightness >= f64::from(light_min),
    }
}

/// Picks the candidate to download. The thumbnail fetcher is injected so the choice is testable
/// without a network.
pub fn pick(
    candidates: &[WallpaperCandidate],
    query: &WallpaperQuery,
    dark_mode_max_brightness: i32,
    light_mode_min_brightness: i32,
    fetch: impl Fn(&str) -> Result<Vec<u8>, FetchError>,
    logger: &Logger,
) -> WallpaperCandidate {
    assert!(
        !candidates.is_empty(),
        "pick() is only called with at least one candidate"
    );

    let Some(mode) = query.preferred_mode else {
        return candidates[fastrand::usize(..candidates.len())].clone();
    };

    let mut sampled: Vec<&WallpaperCandidate> = candidates.iter().collect();
    fastrand::shuffle(&mut sampled);
    sampled.truncate(MAX_THUMBNAIL_CHECKS);

    let mut closest: Option<&WallpaperCandidate> = None;
    let mut closest_distance = f64::MAX;

    for candidate in sampled {
        let url = candidate
            .thumbnail_url
            .as_deref()
            .unwrap_or(candidate.image_url.as_str());

        let brightness = match fetch(url)
            .and_then(|bytes| average_brightness(&bytes).map_err(FetchError::permanent))
        {
            Ok(brightness) => brightness,
            // A flaky thumbnail must not sink the whole run.
            Err(_) => continue,
        };

        if matches_mode(
            mode,
            brightness,
            dark_mode_max_brightness,
            light_mode_min_brightness,
        ) {
            logger.log(format!(
                "Theme match: picked brightness={brightness:.0} for {} mode (provider={}).",
                mode.as_str(),
                candidate.provider_name
            ));
            return candidate.clone();
        }

        let target = if mode == ThemeMode::Dark { 0.0 } else { 255.0 };
        let distance = (brightness - target).abs();
        if distance < closest_distance {
            closest_distance = distance;
            closest = Some(candidate);
        }
    }

    match closest {
        Some(candidate) => {
            logger.log(format!(
                "No exact brightness match for {} mode; using the closest candidate (distance={closest_distance:.0}).",
                mode.as_str()
            ));
            candidate.clone()
        }
        None => {
            logger.log("Every thumbnail check failed; picking a candidate at random.");
            candidates[fastrand::usize(..candidates.len())].clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperCategory;
    use crate::providers::WallpaperOrientation;

    fn query(preferred_mode: Option<ThemeMode>) -> WallpaperQuery {
        WallpaperQuery {
            category: WallpaperCategory::Anime,
            min_width: 1920,
            min_height: 1080,
            preferred_mode,
            orientation: WallpaperOrientation::Landscape,
        }
    }

    fn candidate(id: &'static str) -> WallpaperCandidate {
        WallpaperCandidate {
            provider_name: "wallhaven",
            id: id.to_string(),
            image_url: format!("https://example.test/{id}.jpg"),
            thumbnail_url: Some(format!("https://example.test/{id}-thumb.jpg")),
            width: 3840,
            height: 2160,
        }
    }

    fn solid_jpeg(level: u8) -> Vec<u8> {
        use image::ImageEncoder;

        let image = image::RgbImage::from_pixel(32, 32, image::Rgb([level, level, level]));
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
            .write_image(image.as_raw(), 32, 32, image::ExtendedColorType::Rgb8)
            .expect("encode fixture");
        bytes
    }

    #[test]
    fn given_dark_mode_thresholds_when_checking_brightness_then_only_dark_pixels_match() {
        assert!(matches_mode(ThemeMode::Dark, 40.0, 95, 150));
        assert!(!matches_mode(ThemeMode::Dark, 120.0, 95, 150));
        assert!(matches_mode(ThemeMode::Light, 200.0, 95, 150));
        assert!(!matches_mode(ThemeMode::Light, 120.0, 95, 150));
    }

    #[test]
    fn given_dark_mode_when_one_thumbnail_is_dark_then_that_candidate_wins() {
        let dark = candidate("dark");
        let light = candidate("light");
        let candidates = vec![dark.clone(), light];

        let picked = pick(
            &candidates,
            &query(Some(ThemeMode::Dark)),
            95,
            150,
            |url| {
                if url.contains("dark") {
                    Ok(solid_jpeg(10))
                } else {
                    Ok(solid_jpeg(250))
                }
            },
            &Logger::stderr_only(),
        );

        assert_eq!(picked.id, "dark");
    }

    #[test]
    fn given_no_candidate_matches_when_picking_then_the_closest_one_is_used() {
        let nearly_dark = candidate("nearly-dark");
        let bright = candidate("bright");
        let candidates = vec![bright, nearly_dark.clone()];

        let picked = pick(
            &candidates,
            &query(Some(ThemeMode::Dark)),
            20,
            200,
            |url| {
                if url.contains("nearly-dark") {
                    Ok(solid_jpeg(60))
                } else {
                    Ok(solid_jpeg(240))
                }
            },
            &Logger::stderr_only(),
        );

        assert_eq!(picked.id, "nearly-dark");
    }

    #[test]
    fn given_every_thumbnail_fails_when_picking_then_a_candidate_is_still_returned() {
        let candidates = vec![candidate("a"), candidate("b")];

        let picked = pick(
            &candidates,
            &query(Some(ThemeMode::Light)),
            95,
            150,
            |_| Err(FetchError::transient("offline")),
            &Logger::stderr_only(),
        );

        assert!(candidates.iter().any(|c| c.id == picked.id));
    }

    #[test]
    fn given_no_theme_preference_when_picking_then_no_thumbnail_is_fetched() {
        let candidates = vec![candidate("a")];

        let picked = pick(
            &candidates,
            &query(None),
            95,
            150,
            |_| panic!("no fetch should happen without a theme preference"),
            &Logger::stderr_only(),
        );

        assert_eq!(picked.id, "a");
    }
}
