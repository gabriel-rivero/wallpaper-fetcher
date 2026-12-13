// CLI shell: parses flags, resolves paths, dispatches to a single pass, watch mode, or the systemd
// unit management, and maps the outcome to an exit code.

use clap::Parser;
use wallpaper_fetcher::config::{self, Paths};
use wallpaper_fetcher::logging::Logger;
use wallpaper_fetcher::{RunOutcome, startup};

/// Fetches a random anime/video-game wallpaper, crops it to each display's exact resolution and
/// sets it as the Plasma 6 wallpaper.
#[derive(Debug, Parser)]
#[command(name = "wallpaper-fetcher", version, about, long_about = None)]
struct Cli {
    /// Fetch and set the wallpaper(s) once, then exit (default).
    #[arg(long, conflicts_with_all = ["watch", "install", "uninstall"])]
    run: bool,

    /// Apply once, then keep running and repeat whenever a display changes. Started by the unit.
    #[arg(long, conflicts_with_all = ["install", "uninstall"])]
    watch: bool,

    /// Write and enable the systemd user unit that runs --watch at login.
    #[arg(long, conflicts_with = "uninstall")]
    install: bool,

    /// Disable and remove the systemd user unit.
    #[arg(long)]
    uninstall: bool,

    /// One-off category override: anime, games, or random. Not persisted.
    #[arg(long, value_name = "anime|games|random")]
    category: Option<String>,
}

fn main() {
    let cli = Cli::parse();
    std::process::exit(run(cli));
}

fn run(cli: Cli) -> i32 {
    let paths = Paths::resolve();
    if let Err(err) = paths.create_dirs() {
        eprintln!("wallpaper-fetcher: cannot create its directories: {err}");
        return wallpaper_fetcher::EXIT_ERROR;
    }

    let logger = Logger::new(&paths.log_file(), true);

    if cli.install {
        return install(&paths, &logger);
    }
    if cli.uninstall {
        return uninstall(&paths, &logger);
    }

    let (mut config, warning) = config::load_or_create(&paths);
    if let Some(warning) = warning {
        logger.log(warning);
    }
    if let Some(category) = &cli.category {
        config.category = category.clone();
    }

    let outcome = if cli.watch {
        wallpaper_fetcher::run_watch(&config, &paths, &logger)
    } else {
        wallpaper_fetcher::run_once(&config, &paths, &logger)
    };

    report(&logger, &outcome);
    outcome.exit_code()
}

fn install(paths: &Paths, logger: &Logger) -> i32 {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            logger.log(format!("Cannot resolve this executable's path: {err}"));
            return wallpaper_fetcher::EXIT_ERROR;
        }
    };
    let unit = startup::unit_for_config_dir(&paths.config_dir);

    // The unit's ExecStart must point at the real binary, not a symlink in a temp build dir.
    let executable = executable.canonicalize().unwrap_or(executable);

    match startup::install(&unit, &executable) {
        Ok(()) => {
            logger.log(format!(
                "Installed and enabled {} (ExecStart={} --watch).",
                unit.file.display(),
                executable.display()
            ));
            wallpaper_fetcher::EXIT_OK
        }
        Err(err) => {
            logger.log(format!("Install failed: {err}"));
            wallpaper_fetcher::EXIT_ERROR
        }
    }
}

fn uninstall(paths: &Paths, logger: &Logger) -> i32 {
    let unit = startup::unit_for_config_dir(&paths.config_dir);

    match startup::uninstall(&unit) {
        Ok(true) => {
            logger.log(format!("Removed {}", unit.file.display()));
            wallpaper_fetcher::EXIT_OK
        }
        Ok(false) => {
            logger.log(format!(
                "No unit at {}; nothing to remove.",
                unit.file.display()
            ));
            wallpaper_fetcher::EXIT_OK
        }
        Err(err) => {
            logger.log(format!("Uninstall failed: {err}"));
            wallpaper_fetcher::EXIT_ERROR
        }
    }
}

fn report(logger: &Logger, outcome: &RunOutcome) {
    match outcome {
        RunOutcome::Success => {}
        RunOutcome::Failed(reason) => logger.log(format!("Giving up: {reason}")),
        RunOutcome::WallpaperUnavailable(reason) => logger.log(format!(
            "Giving up: no usable wallpaper after the configured retries ({reason})."
        )),
    }
}
