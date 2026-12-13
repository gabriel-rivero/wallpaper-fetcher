// Wallhaven search backend (keyless by default); biases anime art and game fan art by category.

use super::{WallpaperCandidate, WallpaperOrientation, WallpaperProvider, WallpaperQuery};
use crate::config::WallpaperCategory;
use crate::http::{FetchError, HttpClient};
use crate::tags;
use crate::theme::ThemeMode;
use crate::util::escape_query_value;
use serde::Deserialize;

/// Wallhaven's dominant-colour search only accepts colours from its fixed swatch list.
const DARK_SWATCH: &str = "000000";
const LIGHT_SWATCH: &str = "ffffff";

pub struct WallhavenProvider {
    api_key: Option<String>,
}

impl WallhavenProvider {
    pub fn new(api_key: Option<&str>) -> Self {
        Self {
            api_key: api_key
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .map(str::to_string),
        }
    }
}

impl WallpaperProvider for WallhavenProvider {
    fn name(&self) -> &'static str {
        "wallhaven"
    }

    fn get_candidates(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
    ) -> Result<Vec<WallpaperCandidate>, FetchError> {
        let candidates = self.search(query, http)?;

        // A portrait/landscape filter can come back empty for niche tags; retry once without it so
        // an orientation preference never costs the whole provider.
        if candidates.is_empty() && query.orientation != WallpaperOrientation::Square {
            let relaxed = WallpaperQuery {
                orientation: WallpaperOrientation::Square,
                ..query.clone()
            };
            return self.search(&relaxed, http);
        }

        Ok(candidates)
    }
}

impl WallhavenProvider {
    fn search(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
    ) -> Result<Vec<WallpaperCandidate>, FetchError> {
        let url = build_search_url(query, self.api_key.as_deref());
        candidates_from_json(&http.get_text(&url)?)
    }
}

/// Maps a Wallhaven search response to candidates.
pub fn candidates_from_json(body: &str) -> Result<Vec<WallpaperCandidate>, FetchError> {
    let response: SearchResponse = serde_json::from_str(body)
        .map_err(|err| FetchError::permanent(format!("wallhaven JSON: {err}")))?;

    Ok(response
        .data
        .into_iter()
        .map(|item| WallpaperCandidate {
            provider_name: "wallhaven",
            id: item.id,
            image_url: item.path,
            thumbnail_url: Some(item.thumbs.small).filter(|thumb| !thumb.trim().is_empty()),
            width: item.dimension_x,
            height: item.dimension_y,
        })
        .collect())
}

/// Wallhaven's search URL; the parameter order matches the Windows build so both make the same call.
pub fn build_search_url(query: &WallpaperQuery, api_key: Option<&str>) -> String {
    let mut parts = vec![
        "sorting=random".to_string(),
        "purity=100".to_string(),
        format!("atleast={}x{}", query.min_width, query.min_height),
    ];

    match query.category {
        WallpaperCategory::Anime => parts.push("categories=010".to_string()),
        _ => {
            parts.push("categories=100".to_string());
            parts.push(format!(
                "q={}",
                escape_query_value(tags::random_game_franchise())
            ));
        }
    }

    match query.orientation {
        WallpaperOrientation::Portrait => parts.push("ratios=portrait".to_string()),
        WallpaperOrientation::Landscape => parts.push("ratios=landscape".to_string()),
        WallpaperOrientation::Square => {}
    }

    if let Some(mode) = query.preferred_mode {
        let swatch = if mode == ThemeMode::Dark {
            DARK_SWATCH
        } else {
            LIGHT_SWATCH
        };
        parts.push(format!("colors={swatch}"));
    }

    if let Some(key) = api_key {
        parts.push(format!("apikey={}", escape_query_value(key)));
    }

    format!("https://wallhaven.cc/api/v1/search?{}", parts.join("&"))
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<Item>,
}

#[derive(Debug, Deserialize)]
struct Item {
    #[serde(default)]
    id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    dimension_x: u32,
    #[serde(default)]
    dimension_y: u32,
    #[serde(default)]
    thumbs: Thumbs,
}

#[derive(Debug, Default, Deserialize)]
struct Thumbs {
    #[serde(default)]
    small: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(category: WallpaperCategory, orientation: WallpaperOrientation) -> WallpaperQuery {
        WallpaperQuery {
            category,
            min_width: 2560,
            min_height: 1440,
            preferred_mode: None,
            orientation,
        }
    }

    #[test]
    fn given_an_anime_query_when_building_the_url_then_the_anime_category_is_requested() {
        let url = build_search_url(
            &query(WallpaperCategory::Anime, WallpaperOrientation::Landscape),
            None,
        );

        assert!(url.starts_with("https://wallhaven.cc/api/v1/search?"));
        assert!(url.contains("sorting=random"));
        assert!(url.contains("purity=100"));
        assert!(url.contains("atleast=2560x1440"));
        assert!(url.contains("categories=010"));
        assert!(url.contains("ratios=landscape"));
        assert!(!url.contains("q="), "anime searches carry no tag query");
        assert!(!url.contains("apikey="));
    }

    #[test]
    fn given_a_games_query_when_building_the_url_then_a_franchise_tag_is_searched() {
        let url = build_search_url(
            &query(WallpaperCategory::Games, WallpaperOrientation::Portrait),
            None,
        );

        assert!(url.contains("categories=100"));
        assert!(url.contains("ratios=portrait"));
        assert!(url.contains("q="));
        // Tags are percent-encoded for spaces (some franchises have them).
        assert!(!url.contains("q=video game"));
    }

    #[test]
    fn given_a_square_orientation_when_building_the_url_then_no_ratio_filter_is_sent() {
        let url = build_search_url(
            &query(WallpaperCategory::Anime, WallpaperOrientation::Square),
            None,
        );

        assert!(!url.contains("ratios="));
    }

    #[test]
    fn given_a_dark_theme_and_an_api_key_when_building_the_url_then_both_are_included() {
        let mut dark = query(WallpaperCategory::Anime, WallpaperOrientation::Landscape);
        dark.preferred_mode = Some(ThemeMode::Dark);
        let url = build_search_url(&dark, Some("secret-key"));

        assert!(url.contains("colors=000000"));
        assert!(url.contains("apikey=secret-key"));

        dark.preferred_mode = Some(ThemeMode::Light);
        assert!(build_search_url(&dark, None).contains("colors=ffffff"));
    }

    #[test]
    fn given_a_search_response_when_parsing_then_candidates_carry_the_image_and_thumbnail() {
        let body = r#"{"data":[{"id":"abc123","path":"https://w.wallhaven.cc/full/ab/abc123.jpg",
            "dimension_x":3840,"dimension_y":2160,
            "thumbs":{"small":"https://th.wallhaven.cc/small/ab/abc123.jpg"}}]}"#;

        let candidates = candidates_from_json(body).expect("parses");

        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.provider_name, "wallhaven");
        assert_eq!(candidate.id, "abc123");
        assert_eq!(
            candidate.image_url,
            "https://w.wallhaven.cc/full/ab/abc123.jpg"
        );
        assert_eq!(
            candidate.thumbnail_url.as_deref(),
            Some("https://th.wallhaven.cc/small/ab/abc123.jpg")
        );
        assert_eq!((candidate.width, candidate.height), (3840, 2160));
    }

    #[test]
    fn given_a_candidate_without_a_thumbnail_when_parsing_then_none_is_recorded() {
        let body = r#"{"data":[{"id":"x","path":"https://w.wallhaven.cc/full/x/x.jpg",
            "dimension_x":1920,"dimension_y":1080,"thumbs":{"small":""}}]}"#;

        let candidates = candidates_from_json(body).expect("parses");

        assert_eq!(candidates[0].thumbnail_url, None);
    }

    #[test]
    fn given_an_empty_response_when_parsing_then_no_candidates_are_produced() {
        let candidates = candidates_from_json(r#"{"data":[]}"#).expect("parses");

        assert!(candidates.is_empty());
    }

    #[test]
    fn given_a_broken_payload_when_parsing_then_it_is_a_permanent_error() {
        let error = candidates_from_json("{\"data\": [oops").expect_err("not JSON");

        assert!(
            !error.is_transient,
            "a malformed payload must not be retried"
        );
        assert!(error.message.contains("wallhaven JSON"));
    }
}
