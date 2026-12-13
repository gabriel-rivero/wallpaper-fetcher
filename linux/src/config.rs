// App configuration: XDG locations, load-or-create config.json (same keys as the Windows build,
// any letter case), and validated accessors for the values the run depends on.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// Ceiling for `BaseDelaySeconds`, so a typo cannot park the watcher for a day between attempts.
const MAX_BASE_DELAY: Duration = Duration::from_secs(3600);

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
            provider_order: crate::providers::PROVIDER_NAMES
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

/// Canonical key spellings. The Windows build reads this file case-insensitively, so a hand-edited
/// `"maxretries"` must mean what it says instead of silently falling back to the default.
const FIELD_NAMES: [&str; 11] = [
    "Category",
    "PerMonitorWallpaper",
    "MaxRetries",
    "BaseDelaySeconds",
    "WallhavenApiKey",
    "ProviderOrder",
    "HedgeProviders",
    "AutoAccentColor",
    "MatchWallpaperToTheme",
    "DarkModeMaxBrightness",
    "LightModeMinBrightness",
];

/// Parses config JSON, normalising key case first.
pub fn parse_json(text: &str) -> Result<AppConfig, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|err| err.to_string())?;
    serde_json::from_value(normalize_keys(value)).map_err(|err| err.to_string())
}

fn normalize_keys(value: serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(map) = value else {
        return value;
    };

    let mut normalised = serde_json::Map::with_capacity(map.len());
    for (key, value) in map {
        match FIELD_NAMES
            .iter()
            .find(|name| name.eq_ignore_ascii_case(&key))
        {
            Some(canonical) => {
                normalised.insert((*canonical).to_string(), value);
            }
            None => {
                normalised.insert(key, value);
            }
        }
    }
    serde_json::Value::Object(normalised)
}

impl AppConfig {
    pub fn resolved_category(&self) -> WallpaperCategory {
        parse_category(&self.category)
    }

    /// Attempts before giving up on a provider set, floored at one so a `0` in the file can't turn
    /// the retry loop into a silent no-op.
    pub fn retry_attempts(&self) -> u32 {
        self.max_retries.max(1)
    }

    /// Backoff base, clamped to a usable Duration: `from_secs_f64` panics on a huge value, and a
    /// negative or NaN one would too.
    pub fn base_delay(&self) -> Duration {
        if !self.base_delay_seconds.is_finite() || self.base_delay_seconds < 0.0 {
            return Duration::ZERO;
        }
        Duration::try_from_secs_f64(self.base_delay_seconds)
            .unwrap_or(MAX_BASE_DELAY)
            .min(MAX_BASE_DELAY)
    }

    /// Luminance threshold for dark-wallpaper matching, clamped to the 0-255 range a stored
    /// brightness can take.
    pub fn dark_mode_max_brightness(&self) -> i32 {
        self.dark_mode_max_brightness.clamp(0, 255)
    }

    /// Luminance threshold for light-wallpaper matching, clamped the same way.
    pub fn light_mode_min_brightness(&self) -> i32 {
        self.light_mode_min_brightness.clamp(0, 255)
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
        let runtime_dir = match get("XDG_RUNTIME_DIR") {
            Some(value) if !value.is_empty() => PathBuf::from(value),
            _ => user_runtime_dir(),
        };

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

    /// Where an unreadable config is kept when the defaults are regenerated, so the API key,
    /// provider order and thresholds a user set by hand are never silently thrown away.
    pub fn rejected_config_file(&self) -> PathBuf {
        self.config_dir.join("config.json.invalid")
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

/// Where to keep the lock when `XDG_RUNTIME_DIR` is unset: the per-user runtime directory if the
/// system provides one, otherwise a uid-named directory rather than a shared `/tmp` file another
/// user could squat.
fn user_runtime_dir() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    if run_user.is_dir() {
        return run_user;
    }
    std::env::temp_dir().join(format!("wallpaper-fetcher-{uid}"))
}

/// Loads `config.json`, writing the defaults when it is absent and keeping a copy of an unreadable
/// one before regenerating.
pub fn load_or_create(paths: &Paths) -> (AppConfig, Option<String>) {
    let path = paths.config_file();

    match fs::read_to_string(&path) {
        Ok(text) => match parse_json(&text) {
            Ok(config) => (config, None),
            Err(err) => {
                let rejected = paths.rejected_config_file();
                let kept = fs::rename(&path, &rejected)
                    .map(|()| format!("kept the old file at {}", rejected.display()))
                    .unwrap_or_else(|rename_err| {
                        format!("could not keep the old file: {rename_err}")
                    });

                let config = AppConfig::default();
                let _ = save(&paths.config_dir, &config);
                (
                    config,
                    Some(format!(
                        "config.json is unreadable ({err}); {kept} and wrote defaults"
                    )),
                )
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let config = AppConfig::default();
            let warning = save(&paths.config_dir, &config)
                .err()
                .map(|err| format!("could not write config.json: {err}"));
            (config, warning)
        }
        Err(err) => (
            AppConfig::default(),
            Some(format!("could not read {}: {err}", path.display())),
        ),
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

    fn temp_paths(label: &str) -> Paths {
        let root = std::env::temp_dir().join(format!(
            "wf-config-{label}-{}-{}",
            std::process::id(),
            fastrand::u32(..)
        ));
        Paths {
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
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
        assert!(
            paths.runtime_dir.ends_with("wallpaper-fetcher-0")
                || paths.runtime_dir.starts_with("/run/user/"),
            "a uid-named directory, not bare /tmp: {}",
            paths.runtime_dir.display()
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

        let config = parse_json(json).expect("config should parse");

        assert_eq!(config.resolved_category(), WallpaperCategory::Games);
        assert!(!config.per_monitor_wallpaper);
        assert_eq!(config.retry_attempts(), 3);
        assert_eq!(config.wallhaven_api_key.as_deref(), Some("abc"));
        assert_eq!(config.provider_order, vec!["picsum", "wallhaven"]);
        assert!(config.hedge_providers);
        assert!(!config.auto_accent_color);
        assert_eq!(config.dark_mode_max_brightness(), 70);
        assert_eq!(
            config.light_mode_min_brightness(),
            150,
            "missing key keeps its default"
        );
    }

    #[test]
    fn given_lowercase_or_camel_case_keys_when_parsing_then_they_are_honoured() {
        // The Windows build reads this file case-insensitively; a hand edit must not mean
        // "default".
        let lowercase = r#"{"CATEGORY":"anime","maxretries":2,"PerMonitorWallpaper":false}"#;
        let parsed = parse_json(lowercase).expect("lowercase keys parse");
        assert_eq!(parsed.resolved_category(), WallpaperCategory::Anime);
        assert_eq!(parsed.retry_attempts(), 2);
        assert!(!parsed.per_monitor_wallpaper);

        let camel = r#"{"category":"games","maxRetries":4,"hedgeProviders":true}"#;
        let parsed = parse_json(camel).expect("camelCase keys parse");
        assert_eq!(parsed.resolved_category(), WallpaperCategory::Games);
        assert_eq!(parsed.retry_attempts(), 4);
        assert!(parsed.hedge_providers);
    }

    #[test]
    fn given_a_partial_config_when_parsing_then_absent_keys_take_defaults() {
        let config = parse_json("{}").expect("empty object should parse");

        assert_eq!(config.category, "random");
        assert!(config.per_monitor_wallpaper);
        assert_eq!(
            config.provider_order,
            crate::providers::PROVIDER_NAMES.to_vec(),
            "the default order comes from the provider registry"
        );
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
    fn given_out_of_range_numbers_when_reading_them_then_they_are_clamped() {
        let config = AppConfig {
            max_retries: 0,
            dark_mode_max_brightness: 900,
            light_mode_min_brightness: -20,
            ..AppConfig::default()
        };

        assert_eq!(config.retry_attempts(), 1);
        assert_eq!(config.dark_mode_max_brightness(), 255);
        assert_eq!(config.light_mode_min_brightness(), 0);
    }

    #[test]
    fn given_a_huge_or_negative_base_delay_when_reading_it_then_no_panic_occurs() {
        let huge = AppConfig {
            base_delay_seconds: 1e300,
            ..AppConfig::default()
        };
        let negative = AppConfig {
            base_delay_seconds: -5.0,
            ..AppConfig::default()
        };
        let not_a_number = AppConfig {
            base_delay_seconds: f64::NAN,
            ..AppConfig::default()
        };

        assert_eq!(huge.base_delay(), MAX_BASE_DELAY);
        assert_eq!(negative.base_delay(), Duration::ZERO);
        assert_eq!(not_a_number.base_delay(), Duration::ZERO);
    }

    #[test]
    fn given_no_config_file_when_loading_then_defaults_are_written() {
        let paths = temp_paths("absent");

        let (config, warning) = load_or_create(&paths);

        assert!(
            warning.is_none(),
            "a first run is not a warning: {warning:?}"
        );
        assert!(paths.config_file().exists());
        assert_eq!(config.category, "random");
    }

    #[test]
    fn given_a_valid_config_when_loading_then_it_is_used_as_is() {
        let paths = temp_paths("valid");
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        std::fs::write(
            paths.config_file(),
            r#"{"Category":"anime","MaxRetries":2}"#,
        )
        .expect("write config");

        let (config, warning) = load_or_create(&paths);

        assert!(warning.is_none());
        assert_eq!(config.resolved_category(), WallpaperCategory::Anime);
        assert_eq!(config.retry_attempts(), 2);
    }

    #[test]
    fn given_a_corrupt_config_when_loading_then_the_original_is_kept_beside_the_defaults() {
        let paths = temp_paths("corrupt");
        std::fs::create_dir_all(&paths.config_dir).expect("config dir");
        let original = r#"{"Category": "games", "MaxRetries": "five"}"#;
        std::fs::write(paths.config_file(), original).expect("write config");

        let (config, warning) = load_or_create(&paths);

        let warning = warning.expect("a corrupt file is reported");
        assert!(warning.contains("unreadable"), "got: {warning}");
        assert!(
            paths.rejected_config_file().exists(),
            "the user's file survives"
        );
        assert_eq!(
            std::fs::read_to_string(paths.rejected_config_file()).expect("kept file"),
            original
        );
        assert_eq!(config.category, "random", "defaults are in effect");
        assert!(paths.config_file().exists(), "a fresh config is written");
    }
}
