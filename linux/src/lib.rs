//! Core of wallpaper-fetcher: one wallpaper pass (fetch, prepare, apply to Plasma) and the watch
//! loop that repeats it when the display layout changes or the last pass failed.

pub mod chain;
pub mod config;
pub mod display;
pub mod download;
pub mod http;
pub mod image_ops;
pub mod logging;
pub mod plasma;
pub mod providers;
pub mod retry;
pub mod startup;
pub mod tags;
pub mod theme;
pub mod util;
pub mod watch;

use chain::ProviderChain;
use config::{AppConfig, Paths, WallpaperCategory};
use display::OutputInfo;
use http::HttpClient;
use logging::Logger;
use plasma::PlasmaSession;
use providers::{WallpaperOrientation, WallpaperQuery};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// Provider metadata times out quickly: a hotplug often coincides with a brief network drop, and a
/// dead API must not stall a display-change update.
const METADATA_TIMEOUT: Duration = Duration::from_secs(8);
/// A full-size download fails when the connection stalls this long, with no overall deadline: a
/// 30 MiB wallpaper on a slow link is legitimate.
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest backoff between image download attempts.
const DOWNLOAD_BACKOFF_CAP: Duration = Duration::from_secs(600);

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_PROVIDERS_EXHAUSTED: i32 = 2;

/// How a pass ended; maps to the process exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Success,
    Failed(String),
    /// No usable image could be fetched (provider queries or the image download), after retries.
    WallpaperUnavailable(String),
}

impl RunOutcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            RunOutcome::Success => EXIT_OK,
            RunOutcome::Failed(_) => EXIT_ERROR,
            RunOutcome::WallpaperUnavailable(_) => EXIT_PROVIDERS_EXHAUSTED,
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, RunOutcome::Success)
    }
}

/// Groups what one wallpaper fetch needs, so each call takes only the screen it is for.
struct WallpaperSource<'a> {
    config: &'a AppConfig,
    chain: &'a ProviderChain,
    metadata_http: &'a HttpClient,
    download_http: &'a HttpClient,
    paths: &'a Paths,
    logger: &'a Logger,
}

impl WallpaperSource<'_> {
    /// Fetches one wallpaper sized for `output`, writes it prepared, and returns its path.
    fn prepare(&self, screen: u32, output: &OutputInfo) -> Result<PathBuf, RunOutcome> {
        let logger = self.logger;
        let config = self.config;

        let category = match config.resolved_category() {
            WallpaperCategory::Random => {
                if fastrand::bool() {
                    WallpaperCategory::Anime
                } else {
                    WallpaperCategory::Games
                }
            }
            other => other,
        };

        let preferred_mode = if config.match_wallpaper_to_theme {
            Some(theme::current_mode(&kdeglobals_path(self.paths)))
        } else {
            None
        };
        if let Some(mode) = preferred_mode {
            logger.log(format!(
                "Plasma desktop theme is {}; biasing wallpaper search toward a matching image.",
                mode.as_str()
            ));
        }

        let orientation = WallpaperOrientation::for_dims(output.width, output.height);
        logger.log(format!(
            "Fetching {category:?} wallpaper for screen {screen} ({}x{}, {}).",
            output.width,
            output.height,
            orientation.as_str()
        ));

        let query = WallpaperQuery {
            category,
            min_width: output.width,
            min_height: output.height,
            preferred_mode,
            orientation,
        };

        let candidates = self
            .chain
            .get_wallpaper(&query, config, self.metadata_http, logger)
            .map_err(|error| RunOutcome::WallpaperUnavailable(error.message))?;

        let plan = download::DownloadPlan {
            attempts: config.retry_attempts(),
            base_delay: config.base_delay(),
            cap: DOWNLOAD_BACKOFF_CAP,
        };
        let (candidate, bytes) = download::first_downloadable(
            &candidates,
            plan,
            self.download_http,
            logger,
            std::thread::sleep,
        )
        .map_err(|failure| RunOutcome::WallpaperUnavailable(failure.message))?;

        let raw_path = self.paths.cache_dir.join(format!(
            "raw_{screen}{}",
            extension_for(&candidate.image_url)
        ));
        std::fs::write(&raw_path, &bytes).map_err(|err| {
            RunOutcome::Failed(format!("writing {} failed: {err}", raw_path.display()))
        })?;

        let final_path = self.paths.cache_dir.join(format!("monitor_{screen}.jpg"));
        image_ops::crop_resize_to_fill(&raw_path, &final_path, output.width, output.height)
            .map_err(RunOutcome::Failed)?;
        let _ = std::fs::remove_file(&raw_path);

        logger.log(format!(
            "Fetched {category:?} wallpaper (id={}, source={}) for screen {screen}.",
            candidate.id, candidate.provider_name
        ));

        Ok(final_path)
    }
}

/// Fetches, prepares and applies wallpapers once.
pub fn run_once(config: &AppConfig, paths: &Paths, logger: &Logger) -> RunOutcome {
    logger.log("=== WallpaperFetcher run started ===");

    let outputs = match display::load_outputs() {
        Ok(outputs) => outputs,
        Err(err) => return RunOutcome::Failed(err),
    };
    let active = display::active_outputs(&outputs);
    if active.is_empty() {
        return RunOutcome::Failed("no enabled displays reported by kscreen-doctor".to_string());
    }

    let detected = active
        .iter()
        .map(|output| {
            format!(
                "{} {}+{}-{}x{}",
                output.name, output.position.0, output.position.1, output.width, output.height
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    logger.log(format!("Detected {} display(s): {detected}", active.len()));

    let chain = ProviderChain::from_config(config, logger);
    logger.log(format!(
        "Wallpaper providers (in order): {}{}",
        chain.provider_names().join(", "),
        if chain.is_hedged() { " [hedged]" } else { "" }
    ));

    let session = match PlasmaSession::connect(logger) {
        Ok(session) => session,
        Err(err) => return RunOutcome::Failed(err),
    };
    let screens = match session.read_screens() {
        Ok(screens) => screens,
        Err(err) => return RunOutcome::Failed(err),
    };
    logger.log(format!(
        "plasmashell reports screen(s): {}",
        plasma::distinct_screen_numbers(&screens)
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    ));

    let targets = plasma::pair_outputs_with_screens(&active, &screens);
    if targets.is_empty() {
        return RunOutcome::Failed(
            "plasmashell has no desktop matching any attached display".to_string(),
        );
    }
    if targets.len() != active.len() {
        logger.log(format!(
            "Warning: {} attached display(s) have no Plasma desktop; using the {} that do.",
            active.len() - targets.len(),
            targets.len()
        ));
    }

    let metadata_http = HttpClient::new(METADATA_TIMEOUT);
    let download_http = HttpClient::for_downloads(DOWNLOAD_IDLE_TIMEOUT);
    let source = WallpaperSource {
        config,
        chain: &chain,
        metadata_http: &metadata_http,
        download_http: &download_http,
        paths,
        logger,
    };

    if config.per_monitor_wallpaper && targets.len() > 1 {
        for (screen, output) in &targets {
            let image = match source.prepare(*screen, output) {
                Ok(image) => image,
                Err(outcome) => return outcome,
            };

            if let Err(err) = session.apply_and_verify(*screen, &image) {
                return RunOutcome::Failed(err);
            }
            logger.log(format!(
                "Set wallpaper for screen {screen} ({}, {}x{}).",
                output.name, output.width, output.height
            ));
        }
    } else {
        // One image spanned across the outputs: size it for the primary display, not whichever
        // happens to be first in the compositor's list.
        let primary = match display::primary_output(&active) {
            Some(primary) => primary.clone(),
            None => return RunOutcome::Failed("no primary display".to_string()),
        };
        let primary_screen =
            match plasma::pair_outputs_with_screens(std::slice::from_ref(&primary), &screens) {
                pairs if !pairs.is_empty() => pairs[0].0,
                _ => targets[0].0,
            };

        let image = match source.prepare(primary_screen, &primary) {
            Ok(image) => image,
            Err(outcome) => return outcome,
        };

        for (screen, _) in &targets {
            if let Err(err) = session.apply_and_verify(*screen, &image) {
                return RunOutcome::Failed(err);
            }
        }
        logger.log(format!(
            "Set wallpaper for all {} display(s) using a {}x{} image sized for {}.",
            targets.len(),
            primary.width,
            primary.height,
            primary.name
        ));
    }

    if config.auto_accent_color {
        theme::ensure_accent_from_wallpaper(logger);
    }

    logger.log("=== WallpaperFetcher run completed successfully ===");
    RunOutcome::Success
}

/// kdeglobals next to this app's config directory (same `$XDG_CONFIG_HOME`).
fn kdeglobals_path(paths: &Paths) -> PathBuf {
    paths
        .config_dir
        .parent()
        .map(|config_home| config_home.join("kdeglobals"))
        .unwrap_or_else(|| PathBuf::from("kdeglobals"))
}

/// File extension for a cached download, from the URL's path.
fn extension_for(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    match path.rsplit('.').next().map(str::to_lowercase).as_deref() {
        Some("png") => ".png",
        Some("webp") => ".webp",
        _ => ".jpg",
    }
}

/// Applies wallpapers once, then keeps applying them on display changes, and retries a run that
/// failed even if no display event ever arrives.
pub fn run_watch(config: &AppConfig, paths: &Paths, logger: &Logger) -> RunOutcome {
    let guard = match watch::acquire_single_instance(&paths.runtime_dir) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            logger.log("Another wallpaper-fetcher watch process is already running; exiting.");
            return RunOutcome::Success;
        }
        Err(err) => return RunOutcome::Failed(err),
    };

    logger.log("=== WallpaperFetcher watch mode started ===");

    let (sender, receiver) = mpsc::channel();
    let _watchers = watch::spawn_display_watchers(sender, logger);
    logger.log("Watching for monitor connect/disconnect and display changes...");

    let mut last_succeeded = run_once(config, paths, logger).is_success();
    if !last_succeeded {
        logger.log(format!(
            "Initial pass did not succeed; retrying every {} minutes \
             and on the next display change.",
            watch::RETRY_TICK.as_secs() / 60
        ));
    }

    loop {
        let Some(batch) = watch::wait_for_change(&receiver, watch::DEBOUNCE, watch::RETRY_TICK)
        else {
            logger.log("Display watchers stopped; leaving watch mode.");
            drop(guard);
            return RunOutcome::Failed("display watchers stopped".to_string());
        };

        if batch.is_idle_tick {
            if last_succeeded {
                continue;
            }
            logger.log("Retrying after the failed pass (no display change needed).");
        } else {
            logger.log(format!(
                "Detected {}; updating wallpapers.",
                watch::describe_reasons(&batch.reasons)
            ));
        }

        let outcome = run_once(config, paths, logger);
        last_succeeded = outcome.is_success();
        if !outcome.is_success() {
            logger.log(format!("Update pass did not succeed: {outcome:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_outcome_when_reading_the_exit_code_then_it_matches_the_windows_build() {
        assert_eq!(RunOutcome::Success.exit_code(), 0);
        assert_eq!(RunOutcome::Failed("x".to_string()).exit_code(), 1);
        assert_eq!(
            RunOutcome::WallpaperUnavailable("x".to_string()).exit_code(),
            2
        );
    }

    #[test]
    fn given_image_urls_when_deriving_the_extension_then_the_download_filename_matches_the_format()
    {
        assert_eq!(
            extension_for("https://w.wallhaven.cc/full/ab/abc123.png"),
            ".png"
        );
    }

    #[test]
    fn given_a_url_with_a_query_when_deriving_the_extension_then_it_uses_the_path() {
        assert_eq!(extension_for("https://pic.test/a.webp?w=2&h=3"), ".webp");
        assert_eq!(extension_for("https://pic.test/a"), ".jpg");
        assert_eq!(extension_for("https://pic.test/a.JPG"), ".jpg");
    }
}
