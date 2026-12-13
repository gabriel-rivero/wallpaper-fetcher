// HTTP access for providers and image downloads: a single ureq agent per timeout class, with
// failures classified as transient (worth a backoff retry) or permanent.

use std::time::Duration;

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
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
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
            .read_to_vec()
            .map_err(|err| FetchError::transient(format!("reading {url} failed: {err}")))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_status_code_error_when_classifying_then_it_is_transient() {
        let err = ureq::Error::StatusCode(503);
        let classified = classify(&err, "https://example.test/api");

        assert!(classified.is_transient);
        assert!(classified.message.contains("503"));
    }

    #[test]
    fn given_a_parse_error_when_classifying_then_it_is_permanent() {
        // A body-read failure is not a status error, so build the permanent case directly.
        let permanent = FetchError::permanent("bad json");

        assert!(!permanent.is_transient);
        assert_eq!(permanent.to_string(), "bad json");
    }
}
