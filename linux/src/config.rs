// App configuration: XDG locations, load-or-create config.json (same keys as the Windows build),
// and category resolution.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Wallpaper subject; `Random` alternates anime and games per monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperCategory {
    Anime,
    Games,
    Random,
}

/// Parses the config's `Category` string; anything unrecognised means `Random`.
pub fn parse_category(value: &str) -> WallpaperCategory {
    match value.trim().to_lowercase().as_str() {
        "anime" => WallpaperCategory::Anime,
        "games" | "game" => WallpaperCategory::Games,
        _ => WallpaperCategory::Random,
    }
}

/// User settings, stored as `config.json` with the same PascalCase keys the Windows build writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub category: String,
    pub per_monitor_wallpaper: bool,
    pub max_retries: u32,
    pub base_delay_seconds: f64,
    pub wallhaven_api_key: Option<String>,
    pub provider_order: Vec<String>,
    pub hedge_providers: bool,
    pub auto_accent_color: bool,
    pub match_wallpaper_to_theme: bool,
    pub dark_mode_max_brightness: i32,
    pub light_mode_min_brightness: i32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            category: "random".to_string(),
            per_monitor_wallpaper: true,
            max_retries: 5,
            base_delay_seconds: 5.0,
            wallhaven_api_key: None,
            provider_order: ["wallhaven", "konachan", "yandere", "picsum"]
                .iter()
                .map(|name| name.to_string())
                .collect(),
            hedge_providers: false,
            auto_accent_color: true,
            match_wallpaper_to_theme: true,
            dark_mode_max_brightness: 95,
            light_mode_min_brightness: 150,
        }
    }
}

impl AppConfig {
    pub fn resolved_category(&self) -> WallpaperCategory {
        parse_category(&self.category)
    }

    /// Attempts before giving up on a provider set, floored at one so a `0` in the file can't
    /// turn the retry loop into a silent no-op.
    pub fn retry_attempts(&self) -> u32 {
        self.max_retries.max(1)
    }

    pub fn base_delay(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.base_delay_seconds.max(0.0))
    }
}

/// XDG directories this app reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Paths {
    /// Resolves locations from the process environment.
    pub fn resolve() -> Self {
        Self::from_env(|key| std::env::var_os(key))
    }

    /// Resolves locations from an injected environment lookup, so the XDG rules stay testable.
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let home = get("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let config_home = xdg_dir(&get, "XDG_CONFIG_HOME", home.join(".config"));
        let cache_home = xdg_dir(&get, "XDG_CACHE_HOME", home.join(".cache"));
        let state_home = xdg_dir(&get, "XDG_STATE_HOME", home.join(".local/state"));
        let runtime_dir = xdg_dir(&get, "XDG_RUNTIME_DIR", PathBuf::from("/tmp"));

        Self {
            config_dir: config_home.join("wallpaper-fetcher"),
            cache_dir: cache_home.join("wallpaper-fetcher").join("wallpapers"),
            log_dir: state_home.join("wallpaper-fetcher").join("logs"),
            runtime_dir,
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn log_file(&self) -> PathBuf {
        self.log_dir.join("wallpaperfetcher.log")
    }

    pub fn create_dirs(&self) -> std::io::Result<()> {
        for dir in [&self.config_dir, &self.cache_dir, &self.log_dir] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

fn xdg_dir(get: &impl Fn(&str) -> Option<OsString>, key: &str, fallback: PathBuf) -> PathBuf {
    match get(key) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => fallback,
    }
}

/// Loads `config.json`, writing the defaults when it is absent or unreadable.
pub fn load_or_create(paths: &Paths) -> (AppConfig, Option<String>) {
    let path = paths.config_file();
    if let Ok(text) = fs::read_to_string(&path) {
        match serde_json::from_str::<AppConfig>(&text) {
            Ok(config) => return (config, None),
            Err(err) => {
                let warning = format!("config.json is unreadable ({err}); regenerating defaults");
                let config = AppConfig::default();
                let _ = save(&paths.config_dir, &config);
                return (config, Some(warning));
            }
        }
    }

    let config = AppConfig::default();
    match save(&paths.config_dir, &config) {
        Ok(()) => (config, None),
        Err(err) => (config, Some(format!("could not write config.json: {err}"))),
    }
}

/// Writes the config as pretty JSON at `dir/config.json`.
pub fn save(dir: &Path, config: &AppConfig) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let json = serde_json::to_string_pretty(config)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    fs::write(dir.join("config.json"), json + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| {
            owned
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn given_xdg_vars_set_when_resolving_paths_then_they_are_used() {
        let paths = Paths::from_env(env_from(&[
            ("HOME", "/home/kai"),
            ("XDG_CONFIG_HOME", "/home/kai/.cfg"),
            ("XDG_CACHE_HOME", "/home/kai/.cache2"),
            ("XDG_STATE_HOME", "/home/kai/.state"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]));

        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/kai/.cfg/wallpaper-fetcher")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/home/kai/.cache2/wallpaper-fetcher/wallpapers")
        );
        assert_eq!(
            paths.log_dir,
            PathBuf::from("/home/kai/.state/wallpaper-fetcher/logs")
        );
        assert_eq!(paths.runtime_dir, PathBuf::from("/run/user/1000"));
    }

    #[test]
    fn given_no_xdg_vars_when_resolving_paths_then_home_defaults_are_used() {
        let paths = Paths::from_env(env_from(&[("HOME", "/home/kai")]));

        assert_eq!(
            paths.config_dir,
            PathBuf::from("/home/kai/.config/wallpaper-fetcher")
        );
        assert_eq!(
            paths.log_file(),
            PathBuf::from("/home/kai/.local/state/wallpaper-fetcher/logs/wallpaperfetcher.log")
        );
    }

    #[test]
    fn given_a_windows_config_when_parsing_then_known_keys_load_and_unknown_ones_are_ignored() {
        let json = r#"{
            "Category": "games",
            "PerMonitorWallpaper": false,
            "MaxRetries": 3,
            "WallhavenApiKey": "abc",
            "ProviderOrder": ["picsum", "wallhaven"],
            "HedgeProviders": true,
            "AutoAccentColor": false,
            "PlayniteBackgroundPath": "C:/Playnite/bg.png",
            "DarkModeMaxBrightness": 70
        }"#;

        let config: AppConfig = serde_json::from_str(json).expect("config should parse");

        assert_eq!(config.resolved_category(), WallpaperCategory::Games);
        assert!(!config.per_monitor_wallpaper);
        assert_eq!(config.retry_attempts(), 3);
        assert_eq!(config.wallhaven_api_key.as_deref(), Some("abc"));
        assert_eq!(config.provider_order, vec!["picsum", "wallhaven"]);
        assert!(config.hedge_providers);
        assert!(!config.auto_accent_color);
        assert_eq!(config.dark_mode_max_brightness, 70);
        assert_eq!(
            config.light_mode_min_brightness, 150,
            "missing key keeps its default"
        );
    }

    #[test]
    fn given_a_partial_config_when_parsing_then_absent_keys_take_defaults() {
        let config: AppConfig = serde_json::from_str("{}").expect("empty object should parse");

        assert_eq!(config.category, "random");
        assert!(config.per_monitor_wallpaper);
        assert_eq!(config.provider_order.len(), 4);
        assert_eq!(config.base_delay().as_secs(), 5);
    }

    #[test]
    fn given_category_strings_when_parsing_then_aliases_and_fallbacks_apply() {
        assert_eq!(parse_category("ANIME"), WallpaperCategory::Anime);
        assert_eq!(parse_category(" game "), WallpaperCategory::Games);
        assert_eq!(parse_category("games"), WallpaperCategory::Games);
        assert_eq!(parse_category("random"), WallpaperCategory::Random);
        assert_eq!(parse_category("nonsense"), WallpaperCategory::Random);
    }

    #[test]
    fn given_retries_zero_when_reading_attempts_then_one_attempt_is_used() {
        let config = AppConfig {
            max_retries: 0,
            ..AppConfig::default()
        };

        assert_eq!(config.retry_attempts(), 1);
    }
}
