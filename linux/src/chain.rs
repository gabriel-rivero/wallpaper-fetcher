// Provider chain: resolves the configured providers and acquires a wallpaper from whichever one is
// up — sequential fallback by default, or a parallel hedge (first responder wins). The whole set is
// retried with backoff so an offline-at-login run still recovers.

use crate::config::AppConfig;
use crate::http::HttpClient;
use crate::logging::Logger;
use crate::providers::selector;
use crate::providers::{WallpaperCandidate, WallpaperProvider, WallpaperQuery};
use crate::retry::{RetryExhausted, backoff_delay};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

/// In hedge mode each provider starts this long after the previous one, so a higher-priority
/// provider gets a head start without a dead one blocking the rest.
const HEDGE_STAGGER: Duration = Duration::from_millis(400);

/// Longest backoff between whole-chain attempts.
const BACKOFF_CAP: Duration = Duration::from_secs(600);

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

    /// Runs one attempt (or the whole retry sequence when `config.retry_attempts()` allows) until a
    /// candidate can be chosen.
    pub fn get_wallpaper(
        &self,
        query: &WallpaperQuery,
        config: &AppConfig,
        http: &HttpClient,
        logger: &Logger,
    ) -> Result<WallpaperCandidate, RetryExhausted> {
        let attempts = config.retry_attempts();

        for attempt in 1..=attempts {
            let candidates = if self.hedge {
                self.fetch_hedged(query, http, logger)
            } else {
                self.fetch_sequentially(query, http, logger)
            };

            if !candidates.is_empty() {
                return Ok(selector::pick(
                    &candidates,
                    query,
                    config.dark_mode_max_brightness,
                    config.light_mode_min_brightness,
                    |url| http.get_bytes(url),
                    logger,
                ));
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

        Err(RetryExhausted {
            attempts,
            message: "no provider returned usable candidates".to_string(),
        })
    }

    fn fetch_sequentially(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
        logger: &Logger,
    ) -> Vec<WallpaperCandidate> {
        for provider in &self.providers {
            match provider.get_candidates(query, http) {
                Ok(candidates) if !candidates.is_empty() => {
                    logger.log(format!(
                        "Provider '{}' returned {} candidate(s).",
                        provider.name(),
                        candidates.len()
                    ));
                    return candidates;
                }
                Ok(_) => logger.log(format!(
                    "Provider '{}' returned no usable candidates; trying next.",
                    provider.name()
                )),
                Err(err) => logger.log(format!(
                    "Provider '{}' failed ({}); trying next.",
                    provider.name(),
                    err.message
                )),
            }
        }

        Vec::new()
    }

    fn fetch_hedged(
        &self,
        query: &WallpaperQuery,
        http: &HttpClient,
        logger: &Logger,
    ) -> Vec<WallpaperCandidate> {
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
        let mut failures = Vec::new();

        for _ in 0..total {
            match receiver.recv() {
                Ok(Ok(candidates)) if !candidates.is_empty() => {
                    logger.log(format!(
                        "Hedged request: a provider won with {} candidate(s).",
                        candidates.len()
                    ));
                    return candidates;
                }
                Ok(Ok(_)) => failures.push("empty result".to_string()),
                Ok(Err(err)) => failures.push(err.message),
                Err(_) => break,
            }
        }

        if !failures.is_empty() {
            logger.log(format!(
                "All hedged providers failed ({}).",
                failures.join("; ")
            ));
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WallpaperCategory;
    use crate::http::FetchError;
    use crate::providers::WallpaperOrientation;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct FixedProvider {
        name: &'static str,
        result: Option<WallpaperCandidate>,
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
            match &self.result {
                Some(candidate) => Ok(vec![candidate.clone()]),
                None => Err(FetchError::transient("service down")),
            }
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

    fn candidate(provider: &'static str) -> WallpaperCandidate {
        WallpaperCandidate {
            provider_name: provider,
            id: format!("{provider}-1"),
            image_url: "https://example.test/1.jpg".to_string(),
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

    #[test]
    fn given_the_first_provider_fails_when_fetching_sequentially_then_the_next_one_is_used() {
        let failed_calls = Arc::new(AtomicU32::new(0));
        let runner_calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![
                Arc::new(FixedProvider {
                    name: "wallhaven",
                    result: None,
                    calls: Arc::clone(&failed_calls),
                    delay: Duration::ZERO,
                }),
                Arc::new(FixedProvider {
                    name: "konachan",
                    result: Some(candidate("konachan")),
                    calls: Arc::clone(&runner_calls),
                    delay: Duration::ZERO,
                }),
            ],
            false,
        );

        let picked = chain
            .get_wallpaper(
                &query(),
                &config_with_no_retries(),
                &http(),
                &Logger::stderr_only(),
            )
            .expect("second provider answers");

        assert_eq!(picked.provider_name, "konachan");
        assert_eq!(failed_calls.load(Ordering::SeqCst), 1);
        assert_eq!(runner_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn given_retries_configured_when_every_provider_fails_then_each_attempt_queries_it_again() {
        let calls = Arc::new(AtomicU32::new(0));
        let chain = ProviderChain::from_providers(
            vec![Arc::new(FixedProvider {
                name: "wallhaven",
                result: None,
                calls: Arc::clone(&calls),
                delay: Duration::ZERO,
            })],
            false,
        );
        let config = AppConfig {
            max_retries: 3,
            base_delay_seconds: 0.0,
            ..AppConfig::default()
        };

        let error = chain
            .get_wallpaper(&query(), &config, &http(), &Logger::stderr_only())
            .expect_err("nothing answers");

        assert_eq!(error.attempts, 3);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn given_hedged_mode_when_a_slow_provider_and_a_fast_one_are_configured_then_the_fast_one_wins()
    {
        let chain = ProviderChain::from_providers(
            vec![
                Arc::new(FixedProvider {
                    name: "wallhaven",
                    result: Some(candidate("wallhaven")),
                    calls: Arc::new(AtomicU32::new(0)),
                    delay: Duration::from_millis(600),
                }),
                Arc::new(FixedProvider {
                    name: "picsum",
                    result: Some(candidate("picsum")),
                    calls: Arc::new(AtomicU32::new(0)),
                    delay: Duration::ZERO,
                }),
            ],
            true,
        );

        let started = std::time::Instant::now();
        let picked = chain
            .get_wallpaper(
                &query(),
                &config_with_no_retries(),
                &http(),
                &Logger::stderr_only(),
            )
            .expect("fast provider answers");

        assert_eq!(picked.provider_name, "picsum");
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

        let chain = ProviderChain::from_config(&config, &Logger::stderr_only());

        assert_eq!(chain.provider_names(), vec!["picsum"]);
    }

    #[test]
    fn given_a_config_with_no_usable_providers_when_resolving_then_wallhaven_is_the_fallback() {
        let config = AppConfig {
            provider_order: vec!["nope".to_string()],
            ..AppConfig::default()
        };

        let chain = ProviderChain::from_config(&config, &Logger::stderr_only());

        assert_eq!(chain.provider_names(), vec!["wallhaven"]);
    }
}
