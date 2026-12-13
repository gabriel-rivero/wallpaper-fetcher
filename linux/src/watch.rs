// Watch mode plumbing: a single-instance lock so a systemd start and a manual run cannot fight over
// the wallpaper, plus the two display-change sources (udev hotplug, layout polling) and the
// debounce that coalesces a hotplug burst into one update.

use crate::logging::Logger;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How long the layout is watched for a second change before a pass starts.
pub const DEBOUNCE: Duration = Duration::from_secs(2);

/// How often the output layout is re-read; udev covers hotplug faster, this catches rotation,
/// resolution and enable/disable changes that produce no device event.
pub const LAYOUT_POLL_INTERVAL: Duration = Duration::from_secs(5);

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
        std::fs::create_dir_all(parent)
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

        loop {
            std::thread::sleep(LAYOUT_POLL_INTERVAL);

            let Ok(outputs) = crate::display::load_outputs() else {
                continue;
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

/// Blocks until a change arrives, then keeps collecting for `debounce` so a hotplug burst becomes
/// one update. Returns `None` when every watcher has gone away.
pub fn wait_for_change(
    receiver: &Receiver<ChangeReason>,
    debounce: Duration,
) -> Option<Vec<ChangeReason>> {
    let first = receiver.recv().ok()?;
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

    Some(reasons)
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

        let reasons = wait_for_change(&receiver, Duration::from_millis(50)).expect("a batch");

        assert_eq!(reasons.len(), 3);
        assert_eq!(
            describe_reasons(&reasons),
            "display layout change and monitor connected/disconnected"
        );
    }

    #[test]
    fn given_no_events_when_every_sender_is_dropped_then_waiting_returns_none() {
        let (sender, receiver) = channel::<ChangeReason>();
        drop(sender);

        assert!(wait_for_change(&receiver, Duration::from_millis(20)).is_none());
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
}
