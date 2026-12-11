//! Laravel responses for admission decisions from the application's counter store.

use std::num::NonZeroU64;

use laravel::http::{IntoResponse, Json, Response, StatusCode, header};
use serde_json::json;
use server_support::rate_limit::{CounterStore, Decision, LimitExceeded, Quotas, StoreUnavailable};
use thiserror::Error;

/// Admission for routes that the application explicitly protects.
#[derive(Debug, Clone)]
pub struct RateLimiter<S> {
    store: S,
}

impl<S: CounterStore> RateLimiter<S> {
    /// Require the application's adapter before registering protected routes.
    ///
    /// # Errors
    ///
    /// Returns [`MissingCounterStore`] if a protected route has no counter store.
    pub fn require(store: Option<S>) -> Result<Self, MissingCounterStore> {
        let store = store.ok_or(MissingCounterStore)?;
        Ok(Self { store })
    }

    /// Check both quotas before executing the business operation.
    ///
    /// # Errors
    ///
    /// Returns [`Rejected::Limited`] when the request exceeded a quota or
    /// [`Rejected::Unavailable`] when the adapter did not return a decision.
    pub async fn check(&self, quotas: Quotas<'_>) -> Result<(), Rejected> {
        match self.store.check_and_consume(quotas).await {
            Ok(Decision::Allowed) => Ok(()),
            Ok(Decision::Limited(limit)) => Err(Rejected::Limited(limit)),
            Err(StoreUnavailable) => Err(Rejected::Unavailable),
        }
    }
}

/// A protected route was configured without an application-owned counter store.
#[derive(Debug, Error)]
#[error("a rate-limited route requires a counter store")]
pub struct MissingCounterStore;

/// A protected route cannot admit the request.
#[derive(Debug, Clone, Copy, Error)]
pub enum Rejected {
    /// At least one configured quota was exhausted.
    #[error("request quota exceeded")]
    Limited(LimitExceeded),
    /// The application-owned adapter was unable to evaluate quotas.
    #[error("rate limit counter store is unavailable")]
    Unavailable,
}

impl Rejected {
    /// Status shared by JSON and Protobuf responses.
    #[must_use]
    pub const fn status(self) -> StatusCode {
        match self {
            Self::Limited(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    /// Delay in whole seconds for the HTTP Retry-After header.
    #[must_use]
    pub const fn retry_after(self) -> Option<NonZeroU64> {
        match self {
            Self::Limited(limit) => Some(limit.retry_after()),
            Self::Unavailable => None,
        }
    }

{%- if server_protobuf %}
    /// Return a Protobuf error with the same HTTP status and delay as the JSON response.
    pub fn into_protobuf_response(self) -> Response {
        use server_support::protobuf;

        let code = match self {
            Self::Limited(_) => 8,   // RESOURCE_EXHAUSTED
            Self::Unavailable => 14, // UNAVAILABLE
        };
        let body = protobuf::encode_status(code, self.to_string(), Vec::new());
        let response = Response::new(body)
            .with_status(self.status())
            .with_header(header::CONTENT_TYPE, protobuf::CONTENT_TYPE);
        self.with_retry_after(response)
    }
{%- endif %}

    fn with_retry_after(self, response: Response) -> Response {
        match self.retry_after() {
            Some(delay) => response.with_header(header::RETRY_AFTER, delay.to_string()),
            None => response,
        }
    }
}

impl IntoResponse for Rejected {
    fn into_response(self) -> Response {
        let response = (self.status(), Json(json!({"message": self.to_string()}))).into_response();
        self.with_retry_after(response)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        collections::HashMap,
        future::{Future, ready},
        num::NonZeroU64,
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use anyhow::Result;
    use laravel::{
        Application,
        config::Env,
        http::{Json, Request},
        routing::Router,
        testing::MakesHttpRequests,
    };
    use serde_json::json;
    use server_support::rate_limit::{Bucket, Quota};

    use super::{
        CounterStore, Decision, LimitExceeded, MissingCounterStore, Quotas, RateLimiter, Rejected,
        StatusCode, StoreUnavailable,
    };

    /// A process-local test adapter with a deterministic clock.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct MemoryStore(Arc<Mutex<MemoryState>>);

    #[derive(Debug, Default)]
    struct MemoryState {
        now: u64,
        buckets: HashMap<String, (u64, u64)>,
    }

    impl MemoryStore {
        /// Create an empty adapter at the start of the epoch.
        #[must_use]
        pub(crate) fn new() -> Self {
            Self::default()
        }

        /// Set the shared clock in seconds.
        pub(crate) fn set_now(&self, seconds: u64) {
            let mut state = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.now = seconds;
        }
    }

    impl CounterStore for MemoryStore {
        fn check_and_consume(
            &self,
            quotas: Quotas<'_>,
        ) -> impl Future<Output = Result<Decision, StoreUnavailable>> + Send {
            // Both counters stay under a single lock for the complete admission decision.
            ready(
                self.0
                    .lock()
                    .map_err(|_| StoreUnavailable)
                    .map(|mut state| state.admit(quotas)),
            )
        }
    }

    impl MemoryState {
        fn admit(&mut self, quotas: Quotas<'_>) -> Decision {
            match (
                self.retry_after(quotas.endpoint()),
                quotas
                    .personal()
                    .and_then(|bucket| self.retry_after(bucket)),
            ) {
                (Some(endpoint), Some(personal)) => {
                    Decision::Limited(LimitExceeded::Both { endpoint, personal })
                }
                (Some(wait), None) => Decision::Limited(LimitExceeded::Endpoint(wait)),
                (None, Some(wait)) => Decision::Limited(LimitExceeded::Personal(wait)),
                (None, None) => {
                    self.debit(quotas.endpoint());
                    if let Some(personal) = quotas.personal() {
                        self.debit(personal);
                    }
                    Decision::Allowed
                }
            }
        }

        fn retry_after(&self, bucket: Bucket<'_>) -> Option<NonZeroU64> {
            let duration = bucket.quota().window_seconds().get();
            let window = self.now / duration;
            let count = self
                .buckets
                .get(bucket.key())
                .filter(|(recorded, _)| *recorded == window)
                .map_or(0, |(_, count)| *count);
            if count >= bucket.quota().capacity() {
                NonZeroU64::new(duration - self.now % duration)
            } else {
                None
            }
        }

        fn debit(&mut self, bucket: Bucket<'_>) {
            let window = self.now / bucket.quota().window_seconds();
            let (recorded, count) = self.buckets.entry(bucket.key().to_owned()).or_default();
            if *recorded != window {
                *recorded = window;
                *count = 0;
            }
            *count = count.saturating_add(1);
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct UnavailableStore;

    impl CounterStore for UnavailableStore {
        fn check_and_consume(
            &self,
            _: Quotas<'_>,
        ) -> impl Future<Output = Result<Decision, StoreUnavailable>> + Send {
            ready(Err(StoreUnavailable))
        }
    }

    #[tokio::test]
    async fn test_should_return_service_unavailable_before_business() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let env = Env::from_iter([("APP_BASE_PATH", directory.path().to_string_lossy().as_ref())]);
        let limiter = RateLimiter::require(Some(UnavailableStore))?;
        let quotas = Quotas::new(bucket("endpoint:widgets", 1, 5), None)?;
        let writes = Arc::new(AtomicUsize::new(0));
        let route_writes = Arc::clone(&writes);
        let app = Application::configure()
            .replace_env(env)
            .with_routing(move |routing, _| {
                routing.api(move |routes| {
                    routes.post("/widgets", move || {
                        let writes = Arc::clone(&route_writes);
                        async move {
                            limiter.check(quotas).await?;
                            writes.fetch_add(1, Ordering::Relaxed);
                            Ok::<_, Rejected>(Json(json!({"saved": true})))
                        }
                    });
                });
            })
            .try_create()?;

        app.post("/api/widgets")
            .await
            .assert_status(StatusCode::SERVICE_UNAVAILABLE)
            .assert_header_missing("retry-after");
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        Ok(())
    }

    fn bucket(key: &str, capacity: u64, seconds: u64) -> Bucket<'_> {
        Bucket::new(
            key,
            Quota::new(
                capacity,
                NonZeroU64::new(seconds).unwrap_or(NonZeroU64::MIN),
            ),
        )
    }

    fn protect_json(
        routes: &mut Router,
        limiter: &RateLimiter<MemoryStore>,
        path: &str,
        endpoint: Bucket<'static>,
    ) {
        let limiter = limiter.clone();
        routes.post(path, move |request: Request| {
            let limiter = limiter.clone();
            async move {
                // The fixture resolves session credentials before building a personal bucket.
                let account_key = match request.header("x-test-session") {
                    Some("test-session-a" | "test-session-b") => Some("person:alice"),
                    Some("test-session-c") => Some("person:bob"),
                    _ => None,
                };
                let personal = account_key.map(|key| bucket(key, 1, 11));
                let quotas = Quotas::new(endpoint, personal).map_err(|_| Rejected::Unavailable)?;
                limiter.check(quotas).await?;
                Ok::<_, Rejected>(Json(json!({"saved": true})))
            }
        });
    }

    fn test_application(directory: &Path, store: MemoryStore) -> Result<Application> {
        let env = Env::from_iter([("APP_BASE_PATH", directory.to_string_lossy().as_ref())]);
        let limiter = RateLimiter::require(Some(store))?;
        let widgets = bucket("endpoint:widgets", 2, 5);
        let avatars = bucket("endpoint:avatars", 2, 5);
        Ok(Application::configure()
            .replace_env(env)
            .with_routing(move |routing, _| {
                routing.api(move |routes| {
                    protect_json(routes, &limiter, "/widgets", widgets);
                    protect_json(routes, &limiter, "/avatars", avatars);
                });
            })
            .try_create()?)
    }

    #[tokio::test]
    async fn test_should_only_debit_when_all_quotas_admit_a_request() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = MemoryStore::new();
        let app = test_application(directory.path(), store.clone())?;

        app.post("/api/widgets")
            .header("x-user-id", "alice")
            .header("x-test-session", "person:alice")
            .await
            .assert_ok();
        app.post("/api/widgets")
            .header("x-test-session", "test-session-a")
            .await
            .assert_ok();
        app.post("/api/avatars")
            .header("x-test-session", "test-session-b")
            .await
            .assert_status(StatusCode::TOO_MANY_REQUESTS)
            .assert_header("retry-after", "11");
        app.post("/api/widgets")
            .header("x-test-session", "test-session-a")
            .await
            .assert_status(StatusCode::TOO_MANY_REQUESTS)
            .assert_header("retry-after", "11");
        app.post("/api/widgets")
            .header("x-test-session", "test-session-c")
            .await
            .assert_status(StatusCode::TOO_MANY_REQUESTS)
            .assert_header("retry-after", "5");

        // Alice's failure did not debit the avatars endpoint.
        app.post("/api/avatars").await.assert_ok();
        app.post("/api/avatars").await.assert_ok();
        store.set_now(5);
        // Rejected by the endpoint earlier, Bob still has his personal allowance.
        app.post("/api/widgets")
            .header("x-test-session", "test-session-c")
            .await
            .assert_ok();
        app.post("/api/widgets")
            .header("x-test-session", "test-session-a")
            .await
            .assert_status(StatusCode::TOO_MANY_REQUESTS)
            .assert_header("retry-after", "6");
        store.set_now(11);
        app.post("/api/avatars")
            .header("x-test-session", "test-session-b")
            .await
            .assert_ok();
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_should_keep_personal_allowance_atomic_across_concurrent_endpoints() -> Result<()>
    {
        use tokio::sync::Barrier;

        const WIDGETS: &str = "/api/widgets";
        const AVATARS: &str = "/api/avatars";
        const REQUESTS: usize = 8;

        let directory = tempfile::tempdir()?;
        let app = test_application(directory.path(), MemoryStore::new())?;
        app.boot()
            .await
            .map_err(|error| anyhow::anyhow!("failed to boot the test application: {error}"))?;
        let start = Arc::new(Barrier::new(REQUESTS));
        let mut requests = tokio::task::JoinSet::new();
        for (route, session) in [(WIDGETS, "test-session-a"), (AVATARS, "test-session-b")]
            .into_iter()
            .cycle()
            .take(REQUESTS)
        {
            let app = app.clone();
            let start = Arc::clone(&start);
            requests.spawn(async move {
                start.wait().await;
                (
                    route,
                    app.post(route)
                        .header("x-test-session", session)
                        .await
                        .status(),
                )
            });
        }
        let mut admitted = Vec::new();
        let mut rejected = 0;
        while let Some(result) = requests.join_next().await {
            let (route, status) = result?;
            match status {
                StatusCode::OK => admitted.push(route),
                StatusCode::TOO_MANY_REQUESTS => rejected += 1,
                status => anyhow::bail!("unexpected response: {status}"),
            }
        }
        assert_eq!((admitted.len(), rejected), (1, REQUESTS - 1));

        // A separate caller can still use the entire remaining endpoint allowance.
        for route in [WIDGETS, AVATARS] {
            let remaining = 2 - usize::from(admitted.contains(&route));
            for _ in 0..remaining {
                app.post(route).await.assert_ok();
            }
            app.post(route)
                .await
                .assert_status(StatusCode::TOO_MANY_REQUESTS);
        }
        Ok(())
    }

    #[test]
    fn test_should_reject_missing_counter_store_at_configuration() {
        assert!(matches!(
            RateLimiter::<MemoryStore>::require(None),
            Err(MissingCounterStore)
        ));
    }

{%- if server_protobuf %}
    #[tokio::test]
    async fn test_should_encode_protobuf_storage_failure_without_retry_after() -> Result<()> {
        use axum::body::to_bytes;
        use laravel::http::header;
        use prost::Message;
        use server_support::protobuf::{CONTENT_TYPE, Status};

        let response = Rejected::Unavailable.into_protobuf_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(CONTENT_TYPE)
        );
        assert!(!response.headers().contains_key(header::RETRY_AFTER));
        let body = to_bytes(response.into_http().into_body(), 256).await?;
        assert_eq!(Status::decode(body)?.code, 14);
        Ok(())
    }
{%- endif %}
}
