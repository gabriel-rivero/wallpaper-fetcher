// Exponential backoff for transient failures (no internet, provider API down), giving up after a
// fixed number of attempts. The sleep is injected so tests run instantly.

use crate::http::FetchError;
use std::time::Duration;

/// Raised when every attempt failed; carries the last error's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryExhausted {
    pub attempts: u32,
    pub message: String,
}

impl std::fmt::Display for RetryExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "gave up after {} attempt(s): {}",
            self.attempts, self.message
        )
    }
}

/// Delay before the next attempt: `base * 2^(attempt-1)` capped so a long outage cannot park the
/// watcher for hours.
pub fn backoff_delay(base: Duration, attempt: u32, cap: Duration) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16);
    let delay = base.saturating_mul(2u32.pow(exponent));
    delay.min(cap)
}

/// Runs `action` until it succeeds, a non-transient error appears, or `max_attempts` is spent.
pub fn run_with_backoff<T, Sleep>(
    mut action: impl FnMut() -> Result<T, FetchError>,
    max_attempts: u32,
    base_delay: Duration,
    cap: Duration,
    mut on_retry: impl FnMut(u32, &FetchError, Duration),
    mut sleep: Sleep,
) -> Result<T, RetryExhausted>
where
    Sleep: FnMut(Duration),
{
    let attempts = max_attempts.max(1);
    let mut last = FetchError::permanent("no attempt was made");

    for attempt in 1..=attempts {
        match action() {
            Ok(value) => return Ok(value),
            Err(err) => {
                if !err.is_transient {
                    return Err(RetryExhausted {
                        attempts: attempt,
                        message: err.message,
                    });
                }
                last = err;
                if attempt == attempts {
                    break;
                }
                let delay = backoff_delay(base_delay, attempt, cap);
                on_retry(attempt, &last, delay);
                sleep(delay);
            }
        }
    }

    Err(RetryExhausted {
        attempts,
        message: last.message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn given_a_base_delay_when_backing_off_then_delays_double_up_to_the_cap() {
        let base = Duration::from_secs(5);
        let cap = Duration::from_secs(600);

        assert_eq!(backoff_delay(base, 1, cap), Duration::from_secs(5));
        assert_eq!(backoff_delay(base, 2, cap), Duration::from_secs(10));
        assert_eq!(backoff_delay(base, 3, cap), Duration::from_secs(20));
        assert_eq!(backoff_delay(base, 8, cap), Duration::from_secs(600));
    }

    #[test]
    fn given_a_flaky_action_when_running_with_backoff_then_it_succeeds_after_retries() {
        let attempts = RefCell::new(0);
        let slept = RefCell::new(Vec::new());

        let result = run_with_backoff(
            || {
                let mut count = attempts.borrow_mut();
                *count += 1;
                if *count < 3 {
                    Err(FetchError::transient("offline"))
                } else {
                    Ok("wallpaper")
                }
            },
            5,
            Duration::from_secs(5),
            Duration::from_secs(60),
            |_, _, _| {},
            |delay| slept.borrow_mut().push(delay),
        );

        assert_eq!(result.expect("third attempt succeeds"), "wallpaper");
        assert_eq!(*attempts.borrow(), 3);
        assert_eq!(
            *slept.borrow(),
            vec![Duration::from_secs(5), Duration::from_secs(10)]
        );
    }

    #[test]
    fn given_a_permanent_error_when_running_with_backoff_then_it_stops_immediately() {
        let attempts = RefCell::new(0);

        let result: Result<(), _> = run_with_backoff(
            || {
                *attempts.borrow_mut() += 1;
                Err(FetchError::permanent("404 not found"))
            },
            5,
            Duration::from_secs(1),
            Duration::from_secs(60),
            |_, _, _| {},
            |_| {},
        );

        assert_eq!(attempts.into_inner(), 1);
        assert_eq!(result.expect_err("permanent error").attempts, 1);
    }

    #[test]
    fn given_transient_failures_when_attempts_run_out_then_retry_exhausted_reports_them() {
        let result: Result<(), _> = run_with_backoff(
            || Err(FetchError::transient("dns failure")),
            3,
            Duration::ZERO,
            Duration::from_secs(60),
            |_, _, _| {},
            |_| {},
        );

        let exhausted = result.expect_err("should give up");
        assert_eq!(exhausted.attempts, 3);
        assert!(exhausted.message.contains("dns failure"));
    }
}
