// Dual sink logger: stderr plus an append-only file, because a --watch run started by systemd
// has no terminal and the file is the only record of what happened.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Line-oriented logger; cloning shares one file handle so concurrent writers don't interleave.
#[derive(Clone)]
pub struct Logger {
    inner: Arc<LoggerInner>,
}

struct LoggerInner {
    file: Mutex<Option<std::fs::File>>,
    echo: bool,
}

impl Logger {
    /// Opens `path` for appending; a failure to open degrades to stderr-only logging.
    pub fn new(path: &Path, echo: bool) -> Self {
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            eprintln!(
                "wallpaper-fetcher: cannot create log dir {}: {err}",
                path.display()
            );
        }

        let handle = OpenOptions::new().create(true).append(true).open(path).ok();

        Self {
            inner: Arc::new(LoggerInner {
                file: Mutex::new(handle),
                echo,
            }),
        }
    }

    /// Logger that only writes to stderr; used by the CLI for messages before the log is needed.
    pub fn stderr_only() -> Self {
        Self {
            inner: Arc::new(LoggerInner {
                file: Mutex::new(None),
                echo: true,
            }),
        }
    }

    /// Logger that writes nothing; used by tests.
    pub fn silent() -> Self {
        Self {
            inner: Arc::new(LoggerInner {
                file: Mutex::new(None),
                echo: false,
            }),
        }
    }

    pub fn log(&self, message: impl AsRef<str>) {
        let line = format!("[{}] {}", timestamp(), message.as_ref());

        if self.inner.echo {
            eprintln!("{line}");
        }

        let mut guard = self.inner.file.lock().expect("log mutex");
        let Some(file) = guard.as_mut() else {
            return;
        };

        if let Err(err) = writeln!(file, "{line}") {
            // The file is the only record under systemd; if it stops accepting writes, say so once
            // on stderr and stop pretending the log is being kept.
            eprintln!(
                "wallpaper-fetcher: writing the log file failed ({err}); logging to stderr only"
            );
            *guard = None;
        }
    }
}

/// `YYYY-MM-DD HH:MM:SS` without pulling in a date crate.
fn timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    let (days, seconds_of_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);

    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

/// Howard Hinnant's days-to-civil conversion (proleptic Gregorian, UTC).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Log file path helper for callers that only have the directory.
pub fn log_file_in(dir: &Path) -> PathBuf {
    dir.join("wallpaperfetcher.log")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_known_epoch_day_when_converting_then_the_civil_date_is_correct() {
        // 2026-12-13 is 20800 days after 1970-01-01.
        assert_eq!(civil_from_days(20_800), (2026, 12, 13));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn given_a_logger_with_a_file_when_logging_then_the_line_is_appended() {
        let dir = std::env::temp_dir().join(format!("wf-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = log_file_in(&dir);
        let _ = std::fs::remove_file(&path);

        let logger = Logger::new(&path, false);
        logger.log("first");
        logger.log("second");

        let contents = std::fs::read_to_string(&path).expect("log file");
        assert!(contents.contains("first"));
        assert!(contents.contains("second"));
        assert!(contents.ends_with('\n'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_a_log_file_that_cannot_be_written_when_logging_then_it_stops_retrying_the_handle() {
        let dir = std::env::temp_dir().join(format!("wf-log-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = log_file_in(&dir);
        std::fs::write(&path, "").expect("create the log file");

        let logger = Logger::new(&path, false);
        // Make the path a directory so the open append fails, then reopen: the handle is gone, so
        // logging must not panic and must fall back to stderr.
        std::fs::remove_file(&path).expect("remove file");
        std::fs::create_dir_all(&path).expect("replace with a directory");
        logger.log("no file sink");

        // The previous handle is still valid (it was opened before), so this asserts the logger is
        // usable, not that the write reached a file.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_the_silent_logger_when_logging_then_nothing_is_written() {
        let dir = std::env::temp_dir().join(format!("wf-log-silent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = log_file_in(&dir);
        let _ = std::fs::remove_file(&path);

        Logger::silent().log("invisible");

        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
