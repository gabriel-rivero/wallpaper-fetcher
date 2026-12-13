// Moebooru-family backend (Konachan, Yande.re): keyless /post.json supporting order:random and
// rating:safe, used as an anime/game fallback when Wallhaven is unreachable.

use super::{WallpaperCandidate, WallpaperOrientation, WallpaperProvider, WallpaperQuery};
use crate::config::WallpaperCategory;
use crate::http::{FetchError, HttpClient};
use crate::tags;
use crate::util::escape_query_value;
use serde::Deserialize;

/// Random posts are over-fetched because the boorus cannot filter by size in the query itself.
const POST_LIMIT: u32 = 100;

pub struct MoebooruProvider {
    name: &'static str,
    base_url: String,
}

impl MoebooruProvider {
    pub fn new(name: &'static str, base_url: &str) -> Self {
        Self {
            name,
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }
}

impl WallpaperProvider for MoebooruProvider {
    fn name(&self) -> &'static str {
        self.name
    }

    fn get_candidates(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
    ) -> Result<Vec<WallpaperCandidate>, FetchError> {
        let url = build_post_url(&self.base_url, query);
        let body = http.get_text(&url)?;

        let posts: Vec<Post> = serde_json::from_str(&body)
            .map_err(|err| FetchError::permanent(format!("{} JSON: {err}", self.name)))?;

        Ok(usable_posts(posts, query)
            .into_iter()
            .map(|post| WallpaperCandidate {
                provider_name: self.name,
                id: post.id.to_string(),
                image_url: post.file_url,
                thumbnail_url: Some(post.preview_url).filter(|url| !url.trim().is_empty()),
                width: post.width,
                height: post.height,
            })
            .collect())
    }
}

/// Builds the `/post.json` URL: always safe-rated and randomised, plus a franchise tag for games.
pub fn build_post_url(base_url: &str, query: &WallpaperQuery) -> String {
    let mut tags = vec!["rating:safe".to_string(), "order:random".to_string()];
    if query.category == WallpaperCategory::Games {
        tags.push(tags::random_game_tag());
    }

    format!(
        "{}/post.json?limit={POST_LIMIT}&tags={}",
        base_url,
        escape_query_value(&tags.join(" "))
    )
}

/// Keeps posts that have a file big enough for the monitor, preferring the monitor's orientation
/// and falling back to every sized post when none match.
pub fn usable_posts(posts: Vec<Post>, query: &WallpaperQuery) -> Vec<Post> {
    let sized: Vec<Post> = posts
        .into_iter()
        .filter(|post| {
            !post.file_url.trim().is_empty()
                && post.width >= query.min_width
                && post.height >= query.min_height
        })
        .collect();

    if query.orientation == WallpaperOrientation::Square {
        return sized;
    }

    let oriented: Vec<Post> = sized
        .iter()
        .filter(|post| is_oriented(post.width, post.height, query.orientation))
        .cloned()
        .collect();

    if oriented.is_empty() { sized } else { oriented }
}

fn is_oriented(width: u32, height: u32, orientation: WallpaperOrientation) -> bool {
    match orientation {
        WallpaperOrientation::Portrait => height > width,
        WallpaperOrientation::Landscape => width > height,
        WallpaperOrientation::Square => true,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Post {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub file_url: String,
    #[serde(default)]
    pub preview_url: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(orientation: WallpaperOrientation) -> WallpaperQuery {
        WallpaperQuery {
            category: WallpaperCategory::Anime,
            min_width: 1920,
            min_height: 1080,
            preferred_mode: None,
            orientation,
        }
    }

    fn post(id: u64, width: u32, height: u32) -> Post {
        Post {
            id,
            file_url: format!("https://konachan.net/image/{id}.jpg"),
            preview_url: format!("https://konachan.net/preview/{id}.jpg"),
            width,
            height,
        }
    }

    #[test]
    fn given_an_anime_query_when_building_the_post_url_then_only_safe_random_posts_are_requested() {
        let url = build_post_url(
            "https://konachan.net",
            &query(WallpaperOrientation::Landscape),
        );

        assert_eq!(
            url,
            "https://konachan.net/post.json?limit=100&tags=rating%3Asafe%20order%3Arandom"
        );
    }

    #[test]
    fn given_a_games_query_when_building_the_post_url_then_a_franchise_tag_is_appended() {
        let mut games = query(WallpaperOrientation::Landscape);
        games.category = WallpaperCategory::Games;

        let url = build_post_url("https://yande.re", &games);
        let tag_list = url.split("tags=").nth(1).expect("tags parameter");

        assert_eq!(
            url,
            format!("https://yande.re/post.json?limit=100&tags={tag_list}")
        );
        assert_eq!(
            tag_list.split("%20").count(),
            3,
            "safe, random and one franchise tag: {url}"
        );
        assert!(
            !tag_list.contains(' '),
            "every part is percent-encoded: {url}"
        );
    }

    #[test]
    fn given_mixed_posts_when_filtering_then_only_large_enough_ones_remain() {
        let posts = vec![post(1, 1920, 1080), post(2, 800, 600), post(3, 2560, 1440)];

        let usable = usable_posts(posts, &query(WallpaperOrientation::Square));

        assert_eq!(usable.iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn given_landscape_posts_when_a_landscape_monitor_is_configured_then_only_landscape_is_kept() {
        let posts = vec![post(1, 2560, 1440), post(2, 1440, 2560)];

        let usable = usable_posts(posts, &query(WallpaperOrientation::Landscape));

        assert_eq!(usable.len(), 1);
        assert_eq!(usable[0].id, 1);
    }

    #[test]
    fn given_no_matching_orientation_when_filtering_then_every_sized_post_is_kept() {
        let posts = vec![post(1, 2560, 1440)];

        let usable = usable_posts(posts, &query(WallpaperOrientation::Portrait));

        assert_eq!(usable.len(), 1, "orientation is a preference, not a filter");
    }

    #[test]
    fn given_a_post_without_a_file_url_when_filtering_then_it_is_dropped() {
        let mut broken = post(2, 2560, 1440);
        broken.file_url = "  ".to_string();

        let usable = usable_posts(vec![broken], &query(WallpaperOrientation::Square));

        assert!(usable.is_empty());
    }
}
