// HTTP access for providers and image downloads: one ureq agent per failure class, with failures
// classified as transient (worth a backoff retry) or permanent (a different candidate is needed).

use std::time::Duration;

/// Largest response body accepted. 4K wallpapers are routinely 10-30 MiB PNGs, and ureq's default
/// 10 MiB read limit rejects a large share of the boorus' sized candidates.
pub const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

/// A failed HTTP request, tagged so the retry policy can decide whether to try again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchError {
    pub is_transient: bool,
    pub message: String,
}

impl FetchError {
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            is_transient: true,
            message: message.into(),
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            is_transient: false,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// Agent wrapper; cloneable and cheap because ureq agents pool connections internally.
#[derive(Debug, Clone)]
pub struct HttpClient {
    agent: ureq::Agent,
}

impl HttpClient {
    /// Agent for small metadata responses: one overall deadline, so a dead API cannot stall a pass.
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .user_agent("WallpaperFetcher-Linux/1.0")
            .build()
            .new_agent();

        Self { agent }
    }

    /// Agent for full-size images: no overall deadline, because a 30 MiB download on a slow link is
    /// legitimate, but a stalled connection still fails after `idle_timeout` without progress.
    pub fn for_downloads(idle_timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_per_read(Some(idle_timeout))
            .timeout_global(Some(Duration::from_secs(300)))
            .user_agent("WallpaperFetcher-Linux/1.0")
            .build()
            .new_agent();

        Self { agent }
    }

    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let mut response = self
            .agent
            .get(url)
            .call()
            .map_err(|err| classify(&err, url))?;

        response
            .body_mut()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_vec()
            .map_err(|err| classify_body(err, url))
    }

    pub fn get_text(&self, url: &str) -> Result<String, FetchError> {
        let bytes = self.get_bytes(url)?;
        String::from_utf8(bytes)
            .map_err(|err| FetchError::permanent(format!("{url} returned non-UTF-8: {err}")))
    }
}

fn classify(err: &ureq::Error, url: &str) -> FetchError {
    match err {
        // Status codes are treated as transient: a rate-limited or briefly 5xx provider recovers,
        // and the provider chain moves on either way.
        ureq::Error::StatusCode(code) => {
            FetchError::transient(format!("{url} returned HTTP {code}"))
        }
        ureq::Error::Timeout(_) => FetchError::transient(format!("{url} timed out")),
        ureq::Error::Io(io_err) => FetchError::transient(format!("{url} failed: {io_err}")),
        ureq::Error::ConnectionFailed => FetchError::transient(format!("{url} could not connect")),
        other => FetchError::permanent(format!("{url} failed: {other}")),
    }
}

/// Body reads fail after the response headers; an over-size body needs a different image, not
/// another attempt at the same one.
fn classify_body(err: ureq::Error, url: &str) -> FetchError {
    match err {
        ureq::Error::BodyExceedsLimit(limit) => FetchError::permanent(format!(
            "{url} is larger than the {} MiB limit",
            limit / (1024 * 1024)
        )),
        other => FetchError::transient(format!("reading {url} failed: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_status_code_error_when_classifying_then_it_is_transient() {
        let classified = classify(&ureq::Error::StatusCode(503), "https://example.test/api");

        assert!(classified.is_transient);
        assert!(classified.message.contains("503"));
    }

    #[test]
    fn given_a_connection_failure_when_classifying_then_it_is_transient() {
        let classified = classify(&ureq::Error::ConnectionFailed, "https://example.test/api");

        assert!(classified.is_transient);
        assert!(classified.message.contains("could not connect"));
    }

    #[test]
    fn given_an_oversize_body_when_classifying_then_it_is_permanent_and_names_the_limit() {
        let classified = classify_body(
            ureq::Error::BodyExceedsLimit(MAX_BODY_BYTES),
            "https://example.test/big.png",
        );

        assert!(
            !classified.is_transient,
            "retrying the same image cannot help"
        );
        assert!(
            classified.message.contains("64 MiB"),
            "got: {}",
            classified.message
        );
    }

    #[test]
    fn given_a_download_agent_when_reading_its_configuration_then_a_stall_fails_without_a_slow_cap()
    {
        // ureq caps read_to_vec at 10 MiB by default; this client must be built for full-size
        // images.
        assert_eq!(MAX_BODY_BYTES, 64 * 1024 * 1024);

        let client = HttpClient::for_downloads(Duration::from_secs(20));

        assert_eq!(
            client.agent.config().timeout_per_read(),
            Some(Duration::from_secs(20))
        );
        assert!(
            client.agent.config().timeouts().global >= Some(Duration::from_secs(120)),
            "a slow but progressing transfer must not be killed"
        );
    }
}
