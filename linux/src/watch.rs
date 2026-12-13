// Watch mode plumbing: a single-instance lock so a systemd start and a manual run cannot fight over
// the wallpaper, the two display-change sources, the debounce that coalesces a hotplug burst into
// one update, and the idle tick that retries a failed pass.

use crate::logging::Logger;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long the layout is watched for a second change before a pass starts.
pub const DEBOUNCE: Duration = Duration::from_secs(2);

/// How often the output layout is re-read; udev covers hotplug faster, this catches rotation,
/// resolution and enable/disable changes that produce no device event.
pub const LAYOUT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// How often a pass that failed is retried when no display event arrives. The provider chain's own
/// retry only covers about a minute, so an offline start would otherwise wait for a hotplug.
pub const RETRY_TICK: Duration = Duration::from_secs(5 * 60);

/// After this many consecutive layout reads fail, each failure is logged again (once a minute).
const POLL_FAILURE_LOG_INTERVAL: u32 = 12;

/// Why a wallpaper pass was scheduled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeReason {
    MonitorHotplug,
    LayoutChange,
}

impl ChangeReason {
    pub fn describe(&self) -> &'static str {
        match self {
            ChangeReason::MonitorHotplug => "monitor connected/disconnected",
            ChangeReason::LayoutChange => "display layout change",
        }
    }
}

/// One debounced wake-up: either a burst of display events, or the idle retry tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub reasons: Vec<ChangeReason>,
    pub is_idle_tick: bool,
}

/// Held for the lifetime of a watch process; the lock is released when dropped.
pub struct SingleInstanceGuard {
    _file: File,
}

impl SingleInstanceGuard {
    pub fn lock_path(runtime_dir: &Path) -> PathBuf {
        runtime_dir.join("wallpaper-fetcher-watch.lock")
    }
}

/// Takes an exclusive lock, or returns `None` when another watch process holds it.
pub fn acquire_single_instance(runtime_dir: &Path) -> Result<Option<SingleInstanceGuard>, String> {
    let path = SingleInstanceGuard::lock_path(runtime_dir);
    if let Some(parent) = path.parent() {
        // 0700: the lock directory may be a uid-named fallback, and no other user should be able
        // to pre-create the lock file and keep the watcher from starting.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|err| format!("creating {} failed: {err}", parent.display()))?;
    }

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|err| format!("opening {} failed: {err}", path.display()))?;

    // SAFETY: flock on an open file descriptor is safe; the descriptor stays owned by `File`.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if locked {
        Ok(Some(SingleInstanceGuard { _file: file }))
    } else {
        Ok(None)
    }
}

/// Starts the udev and layout watchers; both report into `sender`.
pub fn spawn_display_watchers(
    sender: Sender<ChangeReason>,
    logger: &Logger,
) -> Vec<std::thread::JoinHandle<()>> {
    vec![
        spawn_udev_watcher(sender.clone(), logger.clone()),
        spawn_layout_poller(sender, logger.clone()),
    ]
}

/// Watches udev's DRM subsystem for add/remove/change events.
fn spawn_udev_watcher(sender: Sender<ChangeReason>, logger: Logger) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let child = std::process::Command::new("udevadm")
            .args(["monitor", "--udev", "--subsystem-match=drm"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();

        let mut child = match child {
            Ok(child) => child,
            Err(err) => {
                logger.log(format!(
                    "udevadm is unavailable ({err}); relying on layout polling for display changes."
                ));
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            logger.log("udevadm started without a readable stream; relying on layout polling.");
            return;
        };

        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            // Lines look like: "KERNEL[123.456] add /devices/... (drm)".
            let is_display_event =
                line.contains(" add ") || line.contains(" remove ") || line.contains(" change ");
            if is_display_event && sender.send(ChangeReason::MonitorHotplug).is_err() {
                break;
            }
        }

        let _ = child.kill();
        let _ = child.wait();
        // Reaching here means hotplug is no longer being watched; say so instead of leaving the
        // start-up line as the last word.
        logger
            .log("udev hotplug watching stopped (udevadm exited); layout polling is still active.");
    })
}

/// Re-reads the output layout and reports a change when its signature differs from the last one.
fn spawn_layout_poller(
    sender: Sender<ChangeReason>,
    logger: Logger,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut previous = crate::display::load_outputs()
            .map(|outputs| crate::display::layout_signature(&outputs))
            .unwrap_or_default();
        let mut consecutive_failures: u32 = 0;

        loop {
            std::thread::sleep(LAYOUT_POLL_INTERVAL);

            let outputs = match crate::display::load_outputs() {
                Ok(outputs) => {
                    if consecutive_failures > 0 {
                        logger.log(format!(
                            "kscreen-doctor is readable again after \
                             {consecutive_failures} failed poll(s)."
                        ));
                    }
                    consecutive_failures = 0;
                    outputs
                }
                Err(err) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    if consecutive_failures == 1
                        || consecutive_failures.is_multiple_of(POLL_FAILURE_LOG_INTERVAL)
                    {
                        logger.log(format!(
                            "Warning: cannot read the display layout ({err}); \
                             {consecutive_failures} consecutive failure(s). \
                             Display changes may be missed."
                        ));
                    }
                    continue;
                }
            };

            let signature = crate::display::layout_signature(&outputs);
            if signature != previous {
                previous = signature;
                logger.log("Detected display layout change.");
                if sender.send(ChangeReason::LayoutChange).is_err() {
                    return;
                }
            }
        }
    })
}

/// Blocks until a change arrives or the idle tick elapses, then keeps collecting for `debounce`
/// so a hotplug burst becomes one update. Returns `None` when every watcher has gone away.
pub fn wait_for_change(
    receiver: &Receiver<ChangeReason>,
    debounce: Duration,
    idle_tick: Duration,
) -> Option<Batch> {
    let first = match receiver.recv_timeout(idle_tick) {
        Ok(reason) => reason,
        Err(RecvTimeoutError::Timeout) => {
            return Some(Batch {
                reasons: Vec::new(),
                is_idle_tick: true,
            });
        }
        Err(RecvTimeoutError::Disconnected) => return None,
    };

    let mut reasons = vec![first];
    let mut deadline = Instant::now() + debounce;

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }

        match receiver.recv_timeout(deadline - now) {
            Ok(reason) => {
                reasons.push(reason);
                deadline = Instant::now() + debounce;
            }
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    Some(Batch {
        reasons,
        is_idle_tick: false,
    })
}

/// Human-readable summary of a debounced burst, for the log.
pub fn describe_reasons(reasons: &[ChangeReason]) -> String {
    let mut descriptions: Vec<&str> = reasons.iter().map(ChangeReason::describe).collect();
    descriptions.sort_unstable();
    descriptions.dedup();
    descriptions.join(" and ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn given_burst_of_events_when_waiting_with_a_debounce_then_they_arrive_as_one_batch() {
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            sender.send(ChangeReason::MonitorHotplug).expect("send 1");
            sender.send(ChangeReason::MonitorHotplug).expect("send 2");
            sender.send(ChangeReason::LayoutChange).expect("send 3");
        });

        let batch = wait_for_change(
            &receiver,
            Duration::from_millis(50),
            Duration::from_secs(30),
        )
        .expect("a batch");

        assert!(!batch.is_idle_tick);
        assert_eq!(batch.reasons.len(), 3);
        assert_eq!(
            describe_reasons(&batch.reasons),
            "display layout change and monitor connected/disconnected"
        );
    }

    #[test]
    fn given_no_events_when_the_idle_tick_elapses_then_an_empty_batch_is_returned() {
        let (_sender, receiver) = channel::<ChangeReason>();

        let batch = wait_for_change(
            &receiver,
            Duration::from_millis(50),
            Duration::from_millis(30),
        )
        .expect("the tick still reports");

        assert!(batch.is_idle_tick);
        assert!(batch.reasons.is_empty());
    }

    #[test]
    fn given_no_events_when_every_sender_is_dropped_then_waiting_returns_none() {
        let (sender, receiver) = channel::<ChangeReason>();
        drop(sender);

        assert!(
            wait_for_change(
                &receiver,
                Duration::from_millis(20),
                Duration::from_secs(30)
            )
            .is_none()
        );
    }

    #[test]
    fn given_the_lock_is_held_when_acquiring_a_second_time_then_none_is_returned() {
        let dir = std::env::temp_dir().join(format!("wf-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");

        let first = acquire_single_instance(&dir).expect("first lock");
        assert!(first.is_some());

        // flock is per open file description, so a second open in the same process still conflicts.
        let second = acquire_single_instance(&dir).expect("second attempt");
        assert!(second.is_none(), "a second watcher must not start");

        drop(first);
        let third = acquire_single_instance(&dir).expect("third attempt");
        assert!(
            third.is_some(),
            "the lock is released when the first guard drops"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn given_a_missing_runtime_dir_when_acquiring_then_it_is_created_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("wf-watch-new-{}", std::process::id()));
        let nested = dir.join("nested");
        let _ = std::fs::remove_dir_all(&dir);

        let guard = acquire_single_instance(&nested).expect("lock in a new directory");
        assert!(guard.is_some());

        let mode = std::fs::metadata(&nested)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "the lock directory must not be world-readable");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
