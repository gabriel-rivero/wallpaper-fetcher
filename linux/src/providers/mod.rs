// Wallpaper provider abstraction and registry: one backend per wallpaper service, resolved from
// the config's ProviderOrder so the chain can fall back or hedge across several of them.

pub mod moebooru;
pub mod picsum;
pub mod selector;
pub mod wallhaven;

use crate::config::WallpaperCategory;
use crate::http::{FetchError, HttpClient};
use crate::theme::ThemeMode;

/// Which way a monitor is oriented, so providers can be asked for art composed for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperOrientation {
    Landscape,
    Portrait,
    Square,
}

impl WallpaperOrientation {
    pub fn for_dims(width: u32, height: u32) -> Self {
        match width.cmp(&height) {
            std::cmp::Ordering::Greater => WallpaperOrientation::Landscape,
            std::cmp::Ordering::Less => WallpaperOrientation::Portrait,
            std::cmp::Ordering::Equal => WallpaperOrientation::Square,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            WallpaperOrientation::Landscape => "landscape",
            WallpaperOrientation::Portrait => "portrait",
            WallpaperOrientation::Square => "square",
        }
    }
}

/// What the run wants: subject, minimum size, desk brightness to match, and orientation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperQuery {
    pub category: WallpaperCategory,
    pub min_width: u32,
    pub min_height: u32,
    pub preferred_mode: Option<ThemeMode>,
    pub orientation: WallpaperOrientation,
}

/// One image a provider is willing to hand over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperCandidate {
    pub provider_name: &'static str,
    pub id: String,
    pub image_url: String,
    pub thumbnail_url: Option<String>,
    pub width: u32,
    pub height: u32,
}

/// A wallpaper service. Implementations are stateless apart from their configuration.
pub trait WallpaperProvider: Send + Sync {
    fn name(&self) -> &'static str;

    fn get_candidates(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
    ) -> Result<Vec<WallpaperCandidate>, FetchError>;
}

/// Every provider name this build understands, in the order used when the config names none.
pub const PROVIDER_NAMES: [&str; 4] = ["wallhaven", "konachan", "yandere", "picsum"];

/// Builds a provider by config name; `None` means the name is unknown to this build.
pub fn create_provider(name: &str, api_key: Option<&str>) -> Option<Box<dyn WallpaperProvider>> {
    match name.trim().to_lowercase().as_str() {
        "wallhaven" => Some(Box::new(wallhaven::WallhavenProvider::new(api_key))),
        "konachan" => Some(Box::new(moebooru::MoebooruProvider::new(
            "konachan",
            "https://konachan.net",
        ))),
        "yandere" | "yande.re" => Some(Box::new(moebooru::MoebooruProvider::new(
            "yandere",
            "https://yande.re",
        ))),
        "picsum" => Some(Box::new(picsum::PicsumProvider::new())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_every_registered_name_when_creating_a_provider_then_one_is_returned() {
        // Guards the registry: adding a name to PROVIDER_NAMES without a factory arm fails here.
        for name in PROVIDER_NAMES {
            let provider = create_provider(name, None);
            assert!(provider.is_some(), "no factory arm for '{name}'");
            assert_eq!(provider.expect("provider").name(), name);
        }
    }

    #[test]
    fn given_provider_aliases_when_creating_a_provider_then_they_resolve() {
        assert_eq!(
            create_provider("YANDE.RE", None)
                .expect("alias resolves")
                .name(),
            "yandere"
        );
        assert!(create_provider("unknown-service", None).is_none());
    }

    #[test]
    fn given_monitor_dims_when_resolving_orientation_then_the_longer_side_wins() {
        assert_eq!(
            WallpaperOrientation::for_dims(2560, 1440),
            WallpaperOrientation::Landscape
        );
        assert_eq!(
            WallpaperOrientation::for_dims(1080, 1920),
            WallpaperOrientation::Portrait
        );
        assert_eq!(
            WallpaperOrientation::for_dims(1440, 1440),
            WallpaperOrientation::Square
        );
    }
}
