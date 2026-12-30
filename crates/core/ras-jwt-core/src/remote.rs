use crate::http::{HttpClient, HttpLimits, fetch};
use crate::validate::KeySource;
use crate::{JwtError, KeySet, SignatureAlgorithm, VerificationKey};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::time::Instant;
use tracing::{debug, warn};

/// How a [`RemoteJwks`] refreshes and how it limits fetches.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RemoteJwksConfig {
    /// Age at which the key set is fetched again. Default 15 minutes.
    pub refresh_interval: Duration,
    /// Shortest time between two fetches that unknown key IDs cause. Default 10 seconds.
    pub min_refresh_interval: Duration,
    /// How long a key ID stays marked as unknown after a fetch did not contain it.
    /// Default 60 seconds.
    pub unknown_kid_ttl: Duration,
    /// Most key IDs remembered as unknown. Default 1024.
    pub max_unknown_kids: usize,
    /// Timeout and size limit for one fetch.
    pub limits: HttpLimits,
    /// Algorithm pinned to an RSA key that names no `alg`. Default `RS256`.
    pub rsa_default_algorithm: SignatureAlgorithm,
    /// Longest time a key set stays in use after the fetch that brought it, while later
    /// fetches fail. Default `None`: the set is kept until a fetch succeeds.
    ///
    /// Without a limit, a validator that cannot reach the issuer keeps accepting tokens
    /// of a key the issuer has retired. With one, every token is refused with
    /// [`JwtError::KeysUnavailable`] once the set is older than this, until a fetch
    /// succeeds. Set it well above [`RemoteJwksConfig::refresh_interval`], or one failed
    /// refresh empties the validator.
    pub max_stale: Option<Duration>,
}

impl Default for RemoteJwksConfig {
    fn default() -> Self {
        Self {
            refresh_interval: Duration::from_secs(15 * 60),
            min_refresh_interval: Duration::from_secs(10),
            unknown_kid_ttl: Duration::from_secs(60),
            max_unknown_kids: 1024,
            limits: HttpLimits::default(),
            rsa_default_algorithm: SignatureAlgorithm::Rs256,
            max_stale: None,
        }
    }
}

impl RemoteJwksConfig {
    /// Sets [`RemoteJwksConfig::refresh_interval`].
    pub fn with_refresh_interval(mut self, interval: Duration) -> Self {
        self.refresh_interval = interval;
        self
    }

    /// Sets [`RemoteJwksConfig::min_refresh_interval`].
    pub fn with_min_refresh_interval(mut self, interval: Duration) -> Self {
        self.min_refresh_interval = interval;
        self
    }

    /// Sets [`RemoteJwksConfig::unknown_kid_ttl`].
    pub fn with_unknown_kid_ttl(mut self, ttl: Duration) -> Self {
        self.unknown_kid_ttl = ttl;
        self
    }

    /// Sets [`RemoteJwksConfig::limits`].
    pub fn with_limits(mut self, limits: HttpLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Sets [`RemoteJwksConfig::max_stale`].
    pub fn with_max_stale(mut self, max_stale: Duration) -> Self {
        self.max_stale = Some(max_stale);
        self
    }

    /// Sets [`RemoteJwksConfig::rsa_default_algorithm`].
    pub fn with_rsa_default_algorithm(mut self, algorithm: SignatureAlgorithm) -> Self {
        self.rsa_default_algorithm = algorithm;
        self
    }
}

#[derive(Default)]
struct State {
    keys: Option<Arc<KeySet>>,
    /// When the held key set was fetched.
    fetched_at: Option<Instant>,
    /// When the last fetch was attempted, successful or not.
    attempted_at: Option<Instant>,
    /// Whether that fetch failed.
    failed: bool,
    /// Counts completed fetch attempts, so a waiter can tell that one happened.
    generation: u64,
    /// Key IDs a fetch did not contain, with the time the mark expires.
    unknown: HashMap<String, Instant>,
}

impl State {
    fn candidates(&self, kid: &str) -> Vec<Arc<VerificationKey>> {
        let keys = self.keys.as_ref();
        keys.map(|keys| keys.candidates(Some(kid)))
            .unwrap_or_default()
    }

    /// How the last fetch ended, when it ended after `generation`.
    fn outcome_since(&self, generation: u64) -> Option<Result<(), JwtError>> {
        (self.generation != generation).then(|| self.without_key().map(drop))
    }

    /// The answer for a key ID the held set does not contain, when no fetch may be made for it.
    /// It is only known to be missing when the last fetch succeeded.
    fn without_key(&self) -> Result<Vec<Arc<VerificationKey>>, JwtError> {
        if self.failed {
            return Err(JwtError::KeysUnavailable(
                "the last JWKS fetch failed".to_string(),
            ));
        }
        Ok(Vec::new())
    }
}

/// A JWKS document fetched over HTTP and cached.
///
/// A token signed by a key in the cached set is verified without any I/O, except when the set
/// is older than [`RemoteJwksConfig::refresh_interval`]. Then one lookup fetches it again and
/// waits for that, up to the timeout in [`RemoteJwksConfig::limits`]; the others go on with the
/// old set. With [`RemoteJwks::spawn_refresh`] no lookup waits. The rules below only concern key
/// IDs the cache does not hold.
///
/// - An unknown key ID causes a fetch, because the issuer may have rotated.
/// - Concurrent fetches are coalesced into one.
/// - A fetch for an unknown key ID happens at most once per
///   [`RemoteJwksConfig::min_refresh_interval`]. Within that time the token is refused
///   with [`JwtError::UnknownKey`] and nothing is fetched, so a flood of made-up key IDs
///   costs the issuer one request per interval.
/// - A key ID that a fetch did not contain is marked unknown for
///   [`RemoteJwksConfig::unknown_kid_ttl`] and causes no fetch in that time.
///
/// The mark is per key ID. A key ID that was refused only because of the fetch
/// interval is not marked, so a token from a freshly rotated key is accepted as soon
/// as the next fetch runs. Every fetch replaces the whole set, which means a fetch an
/// attacker provoked also brings in the key a valid token is waiting for.
///
/// When a fetch fails, the previous set stays in use, for as long as
/// [`RemoteJwksConfig::max_stale`] allows. By default that is until a fetch succeeds.
/// Nothing is known about any other key ID then, so its token is refused with
/// [`JwtError::KeysUnavailable`] and not as signed by an unknown key.
pub struct RemoteJwks {
    inner: Arc<Inner>,
    fetch_lock: Arc<tokio::sync::Mutex<()>>,
}

struct Inner {
    url: String,
    client: Arc<dyn HttpClient>,
    config: RemoteJwksConfig,
    state: RwLock<State>,
}

impl std::fmt::Debug for RemoteJwks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteJwks")
            .field("url", &self.inner.url)
            .field("config", &self.inner.config)
            .finish()
    }
}

impl RemoteJwks {
    /// A key source for the JWKS document at `url`, with the default configuration.
    ///
    /// Nothing is fetched until the first lookup or [`RemoteJwks::refresh`].
    pub fn new(url: impl Into<String>, client: Arc<dyn HttpClient>) -> Self {
        Self::with_config(url, client, RemoteJwksConfig::default())
    }

    /// A key source for the JWKS document at `url`.
    pub fn with_config(
        url: impl Into<String>,
        client: Arc<dyn HttpClient>,
        config: RemoteJwksConfig,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                url: url.into(),
                client,
                config,
                state: RwLock::default(),
            }),
            fetch_lock: Arc::default(),
        }
    }

    /// The URL the document is fetched from.
    pub fn url(&self) -> &str {
        &self.inner.url
    }

    /// The key set currently held, if any fetch has succeeded.
    ///
    /// It is returned whatever its age. A lookup does not use a set that is older than
    /// [`RemoteJwksConfig::max_stale`].
    pub fn cached(&self) -> Option<Arc<KeySet>> {
        self.read().keys.clone()
    }

    /// The key set a lookup may use: the one held, unless it is older than
    /// [`RemoteJwksConfig::max_stale`].
    fn usable(&self) -> Option<Arc<KeySet>> {
        let state = self.read();
        if let (Some(max_stale), Some(fetched_at)) = (self.inner.config.max_stale, state.fetched_at)
            && Instant::now().duration_since(fetched_at) > max_stale
        {
            return None;
        }
        state.keys.clone()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.inner.read()
    }

    /// Fetches the document now, unless another fetch is in flight; then it waits for
    /// that one. The fetch interval does not apply.
    ///
    /// Fails when the fetch fails. The previous key set stays in use.
    pub async fn refresh(&self) -> Result<(), JwtError> {
        let generation = self.read().generation;
        let lock = self.fetch_lock.clone().lock_owned().await;
        let meanwhile = self.read().outcome_since(generation);
        match meanwhile {
            Some(outcome) => outcome,
            None => self.fetch(lock).await,
        }
    }

    /// Spawns a task that refreshes the key set every half
    /// [`RemoteJwksConfig::refresh_interval`], so lookups never wait for a fetch.
    ///
    /// The first fetch runs at once. After a failed fetch the task tries again after
    /// [`RemoteJwksConfig::min_refresh_interval`], and waits twice as long after each
    /// further failure, up to the regular period. A service that starts before its
    /// issuer therefore has the keys seconds after the issuer answers.
    ///
    /// The task holds a weak reference and ends when the `RemoteJwks` is dropped, or
    /// when the returned handle is aborted.
    pub fn spawn_refresh(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        let period = (self.inner.config.refresh_interval / 2).max(Duration::from_secs(1));
        let first_retry = self
            .inner
            .config
            .min_refresh_interval
            .clamp(Duration::from_secs(1), period);
        tokio::spawn(async move {
            let mut retry = first_retry;
            loop {
                let Some(jwks) = weak.upgrade() else {
                    break;
                };
                let wait = match jwks.refresh().await {
                    Ok(()) => {
                        retry = first_retry;
                        period
                    }
                    Err(error) => {
                        warn!(%error, retry_in = ?retry, "background JWKS refresh failed");
                        let wait = retry;
                        retry = retry.saturating_mul(2).min(period);
                        wait
                    }
                };
                // The owner may drop the key source while the task sleeps.
                drop(jwks);
                tokio::time::sleep(wait).await;
            }
        })
    }

    /// Fetches and stores the document.
    ///
    /// The fetch has a task of its own. A client can hang up in the middle of its request; its
    /// fetch would then not count, and the next made-up key ID would cause another one.
    async fn fetch(&self, lock: tokio::sync::OwnedMutexGuard<()>) -> Result<(), JwtError> {
        let inner = self.inner.clone();
        let fetch = tokio::spawn(async move {
            let _lock = lock;
            inner.fetch().await
        });
        fetch
            .await
            .unwrap_or_else(|error| Err(JwtError::KeysUnavailable(error.to_string())))
    }

    fn fetch_allowed(&self, state: &State, now: Instant) -> bool {
        state.attempted_at.is_none_or(|attempted| {
            now.duration_since(attempted) >= self.inner.config.min_refresh_interval
        })
    }

    fn mark_unknown(&self, kid: &str) {
        let now = Instant::now();
        let mut state = self.inner.write();
        if state.unknown.len() >= self.inner.config.max_unknown_kids {
            state.unknown.retain(|_, expires| *expires > now);
        }
        // When the table is still full the mark is dropped. The fetch interval keeps
        // bounding the fetches, which is the property that matters.
        if state.unknown.len() < self.inner.config.max_unknown_kids {
            state
                .unknown
                .insert(kid.to_string(), now + self.inner.config.unknown_kid_ttl);
        }
    }

    /// Refreshes a set that is older than the refresh interval, if no other caller
    /// already does. A failed refresh leaves the old set in place.
    async fn refresh_if_stale(&self) {
        let stale = {
            let state = self.read();
            let now = Instant::now();
            state
                .fetched_at
                .is_some_and(|at| now.duration_since(at) >= self.inner.config.refresh_interval)
                && self.fetch_allowed(&state, now)
        };
        if stale && let Ok(lock) = self.fetch_lock.clone().try_lock_owned() {
            let _ = self.fetch(lock).await;
        }
    }

    async fn load(&self) -> Result<Arc<KeySet>, JwtError> {
        self.refresh_if_stale().await;
        if let Some(keys) = self.usable() {
            return Ok(keys);
        }
        let generation = self.read().generation;
        let lock = self.fetch_lock.clone().lock_owned().await;
        let (fetched_meanwhile, allowed) = {
            let state = self.read();
            (
                state.generation != generation,
                self.fetch_allowed(&state, Instant::now()),
            )
        };
        if !fetched_meanwhile && allowed {
            self.fetch(lock).await?;
        }
        self.usable()
            .ok_or_else(|| JwtError::KeysUnavailable("the JWKS could not be fetched".to_string()))
    }
}

impl Inner {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn fetch(&self) -> Result<(), JwtError> {
        let result = self.fetch_document().await;
        let now = Instant::now();
        let mut state = self.write();
        state.generation += 1;
        state.attempted_at = Some(now);
        state.failed = result.is_err();
        match result {
            Ok(keys) => {
                state
                    .unknown
                    .retain(|kid, expires| *expires > now && !keys.contains(kid));
                state.keys = Some(Arc::new(keys));
                state.fetched_at = Some(now);
                debug!(url = %self.url, "fetched JWKS");
                Ok(())
            }
            Err(error) => {
                warn!(url = %self.url, %error, "JWKS fetch failed");
                Err(error)
            }
        }
    }

    async fn fetch_document(&self) -> Result<KeySet, JwtError> {
        let request = http::Request::builder()
            .method(http::Method::GET)
            .uri(&self.url)
            .header(http::header::ACCEPT, "application/json")
            .body(Vec::new())
            .map_err(|_| JwtError::KeysUnavailable("invalid JWKS URL".to_string()))?;
        let body = fetch(self.client.as_ref(), request, self.config.limits)
            .await
            .map_err(|err| JwtError::KeysUnavailable(err.to_string()))?;
        KeySet::from_jwks_json_with_rsa_default(&body, self.config.rsa_default_algorithm)
            .map_err(|err| JwtError::KeysUnavailable(err.to_string()))
    }
}

#[async_trait]
impl KeySource for RemoteJwks {
    async fn keys_for(&self, kid: Option<&str>) -> Result<Vec<Arc<VerificationKey>>, JwtError> {
        let keys = self.load().await?;
        let Some(kid) = kid else {
            return Ok(keys.candidates(None));
        };
        let found = keys.candidates(Some(kid));
        if !found.is_empty() {
            return Ok(found);
        }

        let generation = {
            let state = self.read();
            let now = Instant::now();
            if state.unknown.get(kid).is_some_and(|expires| *expires > now) {
                return Ok(Vec::new());
            }
            if !self.fetch_allowed(&state, now) {
                return state.without_key();
            }
            state.generation
        };

        let lock = self.fetch_lock.clone().lock_owned().await;
        let fetched_meanwhile = self.read().generation != generation;
        if fetched_meanwhile {
            // Another caller fetched while we waited. Its answer may predate this
            // token's key, so the key ID is not marked unknown on its account.
            let state = self.read();
            let found = state.candidates(kid);
            return if found.is_empty() {
                state.without_key()
            } else {
                Ok(found)
            };
        }
        self.fetch(lock).await?;
        let found = self.read().candidates(kid);
        if found.is_empty() {
            self.mark_unknown(kid);
        }
        Ok(found)
    }
}
