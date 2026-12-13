// Provider chain: resolves the configured providers and acquires wallpapers from whichever one is
// up — sequential fallback by default, or a parallel hedge (first responder wins). The whole set is
// retried with backoff, but only for transient failures.

use crate::config::AppConfig;
use crate::http::{FetchError, HttpClient};
use crate::logging::Logger;
use crate::providers::selector;
use crate::providers::{WallpaperCandidate, WallpaperProvider, WallpaperQuery};
use crate::retry::backoff_delay;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// In hedge mode each provider starts this long after the previous one, so a higher-priority
/// provider gets a head start without a dead one blocking the rest.
const HEDGE_STAGGER: Duration = Duration::from_millis(400);

/// Longest backoff between whole-chain attempts.
const BACKOFF_CAP: Duration = Duration::from_secs(600);

/// Why the chain gave up, and whether another attempt could have helped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainError {
    pub attempts: u32,
    pub message: String,
    pub is_transient: bool,
}

impl std::fmt::Display for ChainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// One attempt's result: the candidates, or the reasons every provider was unusable.
type FetchOutcome = Result<Vec<WallpaperCandidate>, FetchError>;

/// The resolved set of providers, in the configured order.
pub struct ProviderChain {
    providers: Vec<Arc<dyn WallpaperProvider>>,
    hedge: bool,
}

impl ProviderChain {
    /// Resolves `config.provider_order`; unknown names are skipped and an empty result falls back to
    /// Wallhaven, matching the Windows build.
    pub fn from_config(config: &AppConfig, logger: &Logger) -> Self {
        let mut providers: Vec<Arc<dyn WallpaperProvider>> = Vec::new();

        for name in &config.provider_order {
            match crate::providers::create_provider(name, config.wallhaven_api_key.as_deref()) {
                Some(provider) => providers.push(Arc::from(provider)),
                None => logger.log(format!(
                    "Ignoring unknown provider '{name}' in ProviderOrder."
                )),
            }
        }

        if providers.is_empty() {
            logger.log("ProviderOrder resolved to nothing; falling back to wallhaven.");
            if let Some(provider) = crate::providers::create_provider("wallhaven", None) {
                providers.push(Arc::from(provider));
            }
        }

        Self {
            providers,
            hedge: config.hedge_providers,
        }
    }

    pub fn from_providers(providers: Vec<Arc<dyn WallpaperProvider>>, hedge: bool) -> Self {
        Self { providers, hedge }
    }

    pub fn provider_names(&self) -> Vec<&'static str> {
        self.providers
            .iter()
            .map(|provider| provider.name())
            .collect()
    }

    pub fn is_hedged(&self) -> bool {
        self.hedge
    }

    /// Returns candidates to try downloading, best first: the brightness-matched pick, then the
    /// rest, so a dead image URL costs one candidate instead of the run.
    pub fn get_wallpaper(
        &self,
        query: &WallpaperQuery,
        config: &AppConfig,
        http: &HttpClient,
        logger: &Logger,
    ) -> Result<Vec<WallpaperCandidate>, ChainError> {
        let attempts = config.retry_attempts();
        let mut last = FetchError::transient("no provider returned usable candidates");

        for attempt in 1..=attempts {
            let candidates = match self.fetch(query, http, logger) {
                Ok(candidates) if !candidates.is_empty() => candidates,
                Ok(_) => {
                    last = FetchError::transient("no provider returned usable candidates");
                    Vec::new()
                }
                Err(err) => {
                    if !err.is_transient {
                        logger.log(format!(
                            "Every provider failed permanently ({}); not retrying.",
                            err.message
                        ));
                        return Err(ChainError {
                            attempts: attempt,
                            message: err.message,
                            is_transient: false,
                        });
                    }
                    last = err;
                    Vec::new()
                }
            };

            if !candidates.is_empty() {
                return Ok(self.rank(candidates, query, config, http, logger));
            }

            if attempt == attempts {
                break;
            }

            let delay = backoff_delay(config.base_delay(), attempt, BACKOFF_CAP);
            logger.log(format!(
                "All providers failed (attempt {attempt}/{attempts}); retrying in {}s...",
                delay.as_secs()
            ));
            std::thread::sleep(delay);
        }

        Err(ChainError {
            attempts,
            message: last.message,
            is_transient: true,
        })
    }

    /// Puts the brightness-matched candidate first and shuffles the rest behind it.
    fn rank(
        &self,
        candidates: Vec<WallpaperCandidate>,
        query: &WallpaperQuery,
        config: &AppConfig,
        http: &HttpClient,
        logger: &Logger,
    ) -> Vec<WallpaperCandidate> {
        let chosen = selector::pick(
            &candidates,
            query,
            config.dark_mode_max_brightness(),
            config.light_mode_min_brightness(),
            |url| http.get_bytes(url),
            logger,
        );

        let mut ranked: Vec<WallpaperCandidate> = Vec::with_capacity(candidates.len());
        ranked.push(chosen.clone());
        let mut rest: Vec<WallpaperCandidate> = candidates
            .into_iter()
            .filter(|candidate| {
                candidate.provider_name != chosen.provider_name || candidate.id != chosen.id
            })
            .collect();
        fastrand::shuffle(&mut rest);
        ranked.extend(rest);
        ranked
    }

    fn fetch(&self, query: &WallpaperQuery, http: &HttpClient, logger: &Logger) -> FetchOutcome {
        if self.hedge {
            self.fetch_hedged(query, http, logger)
        } else {
            self.fetch_sequentially(query, http, logger)
        }
    }

    fn fetch_sequentially(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
        logger: &Logger,
    ) -> FetchOutcome {
        let mut failures: Vec<FetchError> = Vec::new();

        for provider in &self.providers {
            match provider.get_candidates(query, http) {
                Ok(candidates) if !candidates.is_empty() => {
                    logger.log(format!(
                        "Provider '{}' returned {} candidate(s).",
                        provider.name(),
                        candidates.len()
                    ));
                    return Ok(candidates);
                }
                Ok(_) => {
                    logger.log(format!(
                        "Provider '{}' returned no usable candidates; trying next.",
                        provider.name()
                    ));
                    failures.push(FetchError::transient(format!(
                        "{}: no usable candidates",
                        provider.name()
                    )));
                }
                Err(err) => {
                    logger.log(format!(
                        "Provider '{}' failed ({}); trying next.",
                        provider.name(),
                        err.message
                    ));
                    failures.push(FetchError {
                        message: format!("{}: {}", provider.name(), err.message),
                        is_transient: err.is_transient,
                    });
                }
            }
        }

        Err(combine_failures(failures))
    }

    fn fetch_hedged(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
        logger: &Logger,
    ) -> FetchOutcome {
        let (sender, receiver) = mpsc::channel();

        for (index, provider) in self.providers.iter().enumerate() {
            let provider = Arc::clone(provider);
            let query = query.clone();
            let http = http.clone();
            let sender = sender.clone();
            let stagger = HEDGE_STAGGER * index as u32;

            std::thread::spawn(move || {
                if !stagger.is_zero() {
                    std::thread::sleep(stagger);
                }
                let _ = sender.send(provider.get_candidates(&query, &http));
            });
        }
        drop(sender);

        let total = self.providers.len();
        let mut failures: Vec<FetchError> = Vec::new();

        for _ in 0..total {
            match receiver.recv() {
                Ok(Ok(candidates)) if !candidates.is_empty() => {
                    logger.log(format!(
                        "Hedged request: a provider won with {} candidate(s).",
                        candidates.len()
                    ));
                    return Ok(candidates);
                }
                Ok(Ok(_)) => failures.push(FetchError::transient("empty result")),
                Ok(Err(err)) => failures.push(err),
                Err(_) => break,
            }
        }

        Err(combine_failures(failures))
    }
}

/// Joins per-provider failures, keeping them transient unless every one of them was permanent: one
/// provider's broken payload must not stop the run from trying again later.
fn combine_failures(failures: Vec<FetchError>) -> FetchError {
    if failures.is_empty() {
        return FetchError::transient("no provider was configured");
    }

    let is_transient = failures.iter().any(|failure| failure.is_transient);
    let message = failures
        .iter()
        .map(|failure| failure.message.as_str())
        .collect::<Vec<_>>()
        .join("; ");

    FetchError {
        is_transient,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperCategory;
    use crate::providers::WallpaperOrientation;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct FixedProvider {
        name: &'static str,
        result: Result<Vec<WallpaperCandidate>, FetchError>,
        calls: Arc<AtomicU32>,
        delay: Duration,
    }

    impl WallpaperProvider for FixedProvider {
        fn name(&self) -> &'static str {
            self.name
        }

        fn get_candidates(
            &self,
            _query: &WallpaperQuery,
            _http: &HttpClient,
        ) -> Result<Vec<WallpaperCandidate>, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                std::thread::sleep(self.delay);
            }
            self.result.clone()
        }
    }

    fn query() -> WallpaperQuery {
        WallpaperQuery {
            category: WallpaperCategory::Anime,
            min_width: 1920,
            min_height: 1080,
            preferred_mode: None,
            orientation: WallpaperOrientation::Landscape,
        }
    }

    fn candidate(provider: &'static str, id: &str) -> WallpaperCandidate {
        WallpaperCandidate {
            provider_name: provider,
            id: id.to_string(),
            image_url: format!("https://example.test/{provider}/{id}.jpg"),
            thumbnail_url: None,
            width: 3840,
            height: 2160,
        }
    }

    fn config_with_no_retries() -> AppConfig {
        AppConfig {
            max_retries: 1,
            base_delay_seconds: 0.0,
            ..AppConfig::default()
        }
    }

    fn http() -> HttpClient {
        HttpClient::new(Duration::from_millis(50))
    }

    fn fixed(
        name: &'static str,
        result: Result<Vec<WallpaperCandidate>, FetchError>,
        calls: &Arc<AtomicU32>,
    ) -> Arc<dyn WallpaperProvider> {
        Arc::new(FixedProvider {
            name,
            result,
            calls: Arc::clone(calls),
            delay: Duration::ZERO,
        })
    }

    #[test]
    fn given_the_first_provider_fails_when_fetching_sequentially_then_the_next_one_is_used() {
        let failed_calls = Arc::new(AtomicU32::new(0));
        let runner_calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![
                fixed(
                    "wallhaven",
                    Err(FetchError::transient("service down")),
                    &failed_calls,
                ),
                fixed(
                    "konachan",
                    Ok(vec![candidate("konachan", "1")]),
                    &runner_calls,
                ),
            ],
            false,
        );

        let ranked = chain
            .get_wallpaper(
                &query(),
                &config_with_no_retries(),
                &http(),
                &Logger::silent(),
            )
            .expect("second provider answers");

        assert_eq!(ranked[0].provider_name, "konachan");
        assert_eq!(failed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(runner_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn given_every_candidate_when_ranking_then_the_rest_are_returned_for_download_fallback() {
        let calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![fixed(
                "wallhaven",
                Ok(vec![
                    candidate("wallhaven", "a"),
                    candidate("wallhaven", "b"),
                    candidate("wallhaven", "c"),
                ]),
                &calls,
            )],
            false,
        );

        let ranked = chain
            .get_wallpaper(
                &query(),
                &config_with_no_retries(),
                &http(),
                &Logger::silent(),
            )
            .expect("provider answers");

        assert_eq!(
            ranked.len(),
            3,
            "every candidate stays available as a fallback"
        );
        let ids: Vec<&str> = ranked.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids.len(),
            ids.iter().collect::<std::collections::HashSet<_>>().len()
        );
    }

    #[test]
    fn given_retries_configured_when_every_provider_fails_transiently_then_each_attempt_queries_it_again()
     {
        let calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![fixed(
                "wallhaven",
                Err(FetchError::transient("offline")),
                &calls,
            )],
            false,
        );
        let config = AppConfig {
            max_retries: 3,
            base_delay_seconds: 0.0,
            ..AppConfig::default()
        };

        let error = chain
            .get_wallpaper(&query(), &config, &http(), &Logger::silent())
            .expect_err("nothing answers");

        assert_eq!(error.attempts, 3);
        assert!(error.is_transient);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn given_a_permanent_provider_failure_when_fetching_then_it_is_not_retried() {
        let calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![fixed(
                "wallhaven",
                Err(FetchError::permanent("wallhaven JSON: expected value")),
                &calls,
            )],
            false,
        );
        let config = AppConfig {
            max_retries: 5,
            base_delay_seconds: 0.0,
            ..AppConfig::default()
        };

        let error = chain
            .get_wallpaper(&query(), &config, &http(), &Logger::silent())
            .expect_err("payload is broken");

        assert!(!error.is_transient);
        assert_eq!(
            error.attempts, 1,
            "a broken payload must not burn five retries"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(error.message.contains("wallhaven JSON"));
    }

    #[test]
    fn given_a_permanent_and_a_transient_failure_when_combining_then_the_result_is_transient() {
        let combined = combine_failures(vec![
            FetchError::permanent("wallhaven JSON: expected value"),
            FetchError::transient("konachan: timed out"),
        ]);

        assert!(
            combined.is_transient,
            "one retryable provider keeps the run alive"
        );
        assert!(combined.message.contains("wallhaven"));
        assert!(combined.message.contains("konachan"));
    }

    #[test]
    fn given_only_permanent_failures_when_combining_then_the_result_is_permanent() {
        let combined = combine_failures(vec![
            FetchError::permanent("wallhaven JSON: expected value"),
            FetchError::permanent("picsum: 404"),
        ]);

        assert!(!combined.is_transient);
    }

    #[test]
    fn given_hedged_mode_when_a_slow_provider_and_a_fast_one_are_configured_then_the_fast_one_wins()
    {
        let chain = ProviderChain::from_providers(
            vec![
                Arc::new(FixedProvider {
                    name: "wallhaven",
                    result: Ok(vec![candidate("wallhaven", "slow")]),
                    calls: Arc::new(AtomicU32::new(0)),
                    delay: Duration::from_millis(600),
                }),
                Arc::new(FixedProvider {
                    name: "picsum",
                    result: Ok(vec![candidate("picsum", "fast")]),
                    calls: Arc::new(AtomicU32::new(0)),
                    delay: Duration::ZERO,
                }),
            ],
            true,
        );

        let started = std::time::Instant::now();
        let ranked = chain
            .get_wallpaper(
                &query(),
                &config_with_no_retries(),
                &http(),
                &Logger::silent(),
            )
            .expect("fast provider answers");

        assert_eq!(ranked[0].provider_name, "picsum");
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "hedging must not wait for the slower provider"
        );
    }

    #[test]
    fn given_a_config_with_unknown_providers_when_resolving_then_only_known_ones_are_kept() {
        let config = AppConfig {
            provider_order: vec!["nope".to_string(), "picsum".to_string()],
            ..AppConfig::default()
        };

        let chain = ProviderChain::from_config(&config, &Logger::silent());

        assert_eq!(chain.provider_names(), vec!["picsum"]);
    }

    #[test]
    fn given_a_config_with_no_usable_providers_when_resolving_then_wallhaven_is_the_fallback() {
        let config = AppConfig {
            provider_order: vec!["nope".to_string()],
            ..AppConfig::default()
        };

        let chain = ProviderChain::from_config(&config, &Logger::silent());

        assert_eq!(chain.provider_names(), vec!["wallhaven"]);
    }
}
