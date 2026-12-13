// Downloading the chosen candidate, falling through to the next candidate when one image cannot be
// fetched: a dead or oversized URL costs that image, not the run.

use crate::http::{FetchError, HttpClient};
use crate::logging::Logger;
use crate::providers::WallpaperCandidate;
use crate::retry::backoff_delay;
use std::time::Duration;

/// Bounds for one download: attempts per URL, backoff base, and backoff cap.
#[derive(Debug, Clone, Copy)]
pub struct DownloadPlan {
    pub attempts: u32,
    pub base_delay: Duration,
    pub cap: Duration,
}

/// Why every candidate failed, in one message naming each attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFailure {
    pub message: String,
}

/// Returns the first candidate whose image downloads, with its bytes.
///
/// A transient error is retried up to `plan.attempts` times with backoff; a permanent one (oversize
/// body, 404, malformed URL) moves straight to the next candidate, because retrying it cannot help.
pub fn first_downloadable(
    candidates: &[WallpaperCandidate],
    plan: DownloadPlan,
    http: &HttpClient,
    logger: &Logger,
    sleep: impl FnMut(Duration),
) -> Result<(WallpaperCandidate, Vec<u8>), DownloadFailure> {
    first_downloadable_with(candidates, plan, |url| http.get_bytes(url), logger, sleep)
}

/// Same as [`first_downloadable`] with the fetcher injected, so the fallback order is testable.
pub fn first_downloadable_with(
    candidates: &[WallpaperCandidate],
    plan: DownloadPlan,
    mut fetch: impl FnMut(&str) -> Result<Vec<u8>, FetchError>,
    logger: &Logger,
    mut sleep: impl FnMut(Duration),
) -> Result<(WallpaperCandidate, Vec<u8>), DownloadFailure> {
    let attempts = plan.attempts.max(1);
    let mut failures: Vec<String> = Vec::new();

    for candidate in candidates {
        let url = candidate.image_url.as_str();
        let mut attempt = 1;

        loop {
            match fetch(url) {
                Ok(bytes) => return Ok((candidate.clone(), bytes)),
                Err(err) => {
                    if !err.is_transient {
                        logger.log(format!(
                            "Image {} from {} cannot be used ({}); trying the next candidate.",
                            candidate.id, candidate.provider_name, err.message
                        ));
                        failures.push(format!(
                            "{} {}: {}",
                            candidate.provider_name, candidate.id, err.message
                        ));
                        break;
                    }

                    if attempt >= attempts {
                        logger.log(format!(
                            "Downloading {} from {} failed after {attempt} attempt(s) ({}); trying the next candidate.",
                            candidate.id, candidate.provider_name, err.message
                        ));
                        failures.push(format!(
                            "{} {}: {}",
                            candidate.provider_name, candidate.id, err.message
                        ));
                        break;
                    }

                    let delay = backoff_delay(plan.base_delay, attempt, plan.cap);
                    logger.log(format!(
                        "Image download attempt {attempt}/{attempts} for {} failed ({}). Retrying in {}s...",
                        candidate.id,
                        err.message,
                        delay.as_secs()
                    ));
                    sleep(delay);
                    attempt += 1;
                }
            }
        }
    }

    Err(DownloadFailure {
        message: if failures.is_empty() {
            "no candidate was offered".to_string()
        } else {
            failures.join("; ")
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::WallpaperCandidate;

    fn candidate(id: &'static str) -> WallpaperCandidate {
        WallpaperCandidate {
            provider_name: "wallhaven",
            id: id.to_string(),
            image_url: format!("https://example.test/{id}.jpg"),
            thumbnail_url: None,
            width: 2560,
            height: 1440,
        }
    }

    fn plan(attempts: u32) -> DownloadPlan {
        DownloadPlan {
            attempts,
            base_delay: Duration::from_secs(1),
            cap: Duration::from_secs(60),
        }
    }

    #[test]
    fn given_the_first_candidate_downloads_when_fetching_then_no_further_candidate_is_tried() {
        let tried = std::cell::RefCell::new(Vec::new());

        let (picked, bytes) = first_downloadable_with(
            &[candidate("first"), candidate("second")],
            plan(3),
            |url| {
                tried.borrow_mut().push(url.to_string());
                Ok(vec![7u8])
            },
            &Logger::silent(),
            |_| panic!("no backoff when the first attempt succeeds"),
        )
        .expect("first candidate works");

        assert_eq!(picked.id, "first");
        assert_eq!(bytes, vec![7u8]);
        assert_eq!(tried.borrow().len(), 1);
    }

    #[test]
    fn given_a_permanent_error_when_fetching_then_the_next_candidate_is_tried_without_backoff() {
        let slept = std::cell::RefCell::new(Vec::new());

        let (picked, _) = first_downloadable_with(
            &[candidate("oversize"), candidate("good")],
            plan(5),
            |url| {
                if url.contains("oversize") {
                    Err(FetchError::permanent("larger than the 64 MiB limit"))
                } else {
                    Ok(vec![1u8])
                }
            },
            &Logger::silent(),
            |delay| slept.borrow_mut().push(delay),
        )
        .expect("second candidate works");

        assert_eq!(picked.id, "good");
        assert!(
            slept.borrow().is_empty(),
            "a permanent error must not back off"
        );
    }

    #[test]
    fn given_a_transient_error_when_fetching_then_the_same_url_is_retried_with_backoff() {
        let attempts = std::cell::RefCell::new(0);
        let slept = std::cell::RefCell::new(Vec::new());

        let (picked, _) = first_downloadable_with(
            &[candidate("flaky")],
            plan(3),
            |_| {
                let mut count = attempts.borrow_mut();
                *count += 1;
                if *count < 3 {
                    Err(FetchError::transient("connection reset"))
                } else {
                    Ok(vec![2u8])
                }
            },
            &Logger::silent(),
            |delay| slept.borrow_mut().push(delay),
        )
        .expect("third attempt works");

        assert_eq!(picked.id, "flaky");
        assert_eq!(*attempts.borrow(), 3);
        assert_eq!(
            *slept.borrow(),
            vec![Duration::from_secs(1), Duration::from_secs(2)]
        );
    }

    #[test]
    fn given_every_candidate_failing_when_fetching_then_the_failure_names_each_one() {
        let failure = first_downloadable_with(
            &[candidate("a"), candidate("b")],
            plan(1),
            |_| Err(FetchError::permanent("404")),
            &Logger::silent(),
            |_| {},
        )
        .expect_err("nothing downloads");

        assert!(
            failure.message.contains("wallhaven a:"),
            "got: {}",
            failure.message
        );
        assert!(
            failure.message.contains("wallhaven b:"),
            "got: {}",
            failure.message
        );
    }

    #[test]
    fn given_no_candidates_when_fetching_then_the_failure_says_so() {
        let failure =
            first_downloadable_with(&[], plan(1), |_| Ok(Vec::new()), &Logger::silent(), |_| {})
                .expect_err("nothing to download");

        assert_eq!(failure.message, "no candidate was offered");
    }
}
