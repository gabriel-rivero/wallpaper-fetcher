// Lorem Picsum backend: keyless generic photos. Not anime/game art, but always up, so a run still
// changes the wallpaper when every niche provider is down.

use super::{WallpaperCandidate, WallpaperProvider, WallpaperQuery};
use crate::http::{FetchError, HttpClient};
use serde::Deserialize;

/// Picsum serves ~10 pages at this limit; page 1 is the safety net when a random page is empty.
const PAGE_LIMIT: u32 = 100;
const MAX_PAGE: u32 = 10;

pub struct PicsumProvider;

impl PicsumProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PicsumProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl WallpaperProvider for PicsumProvider {
    fn name(&self) -> &'static str {
        "picsum"
    }

    fn get_candidates(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
    ) -> Result<Vec<WallpaperCandidate>, FetchError> {
        let page = fastrand::u32(1..=MAX_PAGE);
        let mut items = self.fetch_list(page, http)?;
        if items.is_empty() && page != 1 {
            items = self.fetch_list(1, http)?;
        }

        if items.is_empty() {
            return Ok(Vec::new());
        }

        let mut usable: Vec<Item> = items
            .iter()
            .filter(|item| item.width >= query.min_width && item.height >= query.min_height)
            .cloned()
            .collect();
        if usable.is_empty() {
            // The catalogue is mostly large; keep going even if the listed sizes look small.
            usable = items;
        }

        Ok(usable.iter().map(|item| candidate(item, query)).collect())
    }
}

impl PicsumProvider {
    fn fetch_list(&self, page: u32, http: &HttpClient) -> Result<Vec<Item>, FetchError> {
        let body = http.get_text(&build_list_url(page))?;
        serde_json::from_str(&body)
            .map_err(|err| FetchError::permanent(format!("picsum JSON: {err}")))
    }
}

/// The list endpoint for one page.
pub fn build_list_url(page: u32) -> String {
    format!("https://picsum.photos/v2/list?page={page}&limit={PAGE_LIMIT}")
}

fn candidate(item: &Item, query: &WallpaperQuery) -> WallpaperCandidate {
    WallpaperCandidate {
        provider_name: "picsum",
        id: item.id.clone(),
        image_url: format!(
            "https://picsum.photos/id/{}/{}/{}",
            item.id, query.min_width, query.min_height
        ),
        thumbnail_url: Some(format!("https://picsum.photos/id/{}/320/180", item.id)),
        width: item.width,
        height: item.height,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Item {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperCategory;
    use crate::providers::WallpaperOrientation;

    fn query() -> WallpaperQuery {
        WallpaperQuery {
            category: WallpaperCategory::Random,
            min_width: 2560,
            min_height: 1440,
            preferred_mode: None,
            orientation: WallpaperOrientation::Landscape,
        }
    }

    #[test]
    fn given_a_page_when_building_the_list_url_then_the_page_and_limit_are_sent() {
        assert_eq!(
            build_list_url(3),
            "https://picsum.photos/v2/list?page=3&limit=100"
        );
    }

    #[test]
    fn given_an_item_when_building_a_candidate_then_the_image_is_sized_to_the_monitor() {
        let item = Item {
            id: "1015".to_string(),
            width: 6000,
            height: 4000,
        };

        let candidate = candidate(&item, &query());

        assert_eq!(
            candidate.image_url,
            "https://picsum.photos/id/1015/2560/1440"
        );
        assert_eq!(
            candidate.thumbnail_url.as_deref(),
            Some("https://picsum.photos/id/1015/320/180")
        );
        assert_eq!(candidate.provider_name, "picsum");
    }

    #[test]
    fn given_a_picsum_listing_when_parsing_then_id_and_dims_are_read() {
        let body =
            r#"[{"id":"0","width":5616,"height":3744},{"id":"1","width":4000,"height":3000}]"#;

        let items: Vec<Item> = serde_json::from_str(body).expect("parses");

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "0");
        assert_eq!(items[1].height, 3000);
    }
}
