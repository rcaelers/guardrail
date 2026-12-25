pub mod backup;
pub mod datetime;
pub mod import_failure;
pub mod jobs;
pub mod product_info;
pub mod settings;
pub mod shutdown;
pub mod symbols;
pub mod token;
pub mod workers;
pub mod version;

use object_store::{ObjectStore, aws::AmazonS3Builder};
use serde::{Deserialize, Serialize};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuthenticatedUser {
    pub id: String,
    pub username: String,
    pub is_admin: bool,
}

impl AuthenticatedUser {
    pub fn new(id: String, username: String, is_admin: bool) -> Self {
        Self {
            id,
            username,
            is_admin,
        }
    }
}

use std::{collections::VecDeque, future::Future, ops::Range, sync::Arc, time::Duration};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SortOrder {
    Ascending,
    Descending,
}

impl SortOrder {
    pub fn to_sql(&self) -> &'static str {
        match self {
            SortOrder::Ascending => "ASC",
            SortOrder::Descending => "DESC",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QueryParams {
    #[serde(default)]
    pub sorting: VecDeque<(String, SortOrder)>,
    pub range: Option<Range<usize>>,
    pub filter: Option<String>,
}

pub async fn init_logging() {
    // let pod = std::env::var("POD_NAME").unwrap_or_default();
    // let ns = std::env::var("POD_NAMESPACE").unwrap_or_default();

    let filter = EnvFilter::try_from_env("RUST_LOG").unwrap_or_else(|_| EnvFilter::new("info"));

    let layer = tracing_subscriber::fmt::layer()
        .json()
        .with_target(false)
        .with_writer(std::io::stdout)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_current_span(false);

    let subscriber = tracing_subscriber::registry().with(filter).with(layer);

    tracing::subscriber::set_global_default(subscriber).expect("setting default subscriber failed");

    tracing_log::LogTracer::init().expect("Failed to set logger");
}

const STARTUP_TIMEOUT: Duration = Duration::from_secs(300);

pub async fn retry_startup<F, Fut, T, E>(dependency: &str, mut init: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let start = std::time::Instant::now();
    let mut attempt = 1u32;
    let mut delay = Duration::from_secs(1);

    loop {
        match init().await {
            Ok(value) => {
                if attempt > 1 {
                    tracing::info!("Connected to {dependency} after {attempt} attempts");
                }
                return value;
            }
            Err(err) => {
                if start.elapsed() >= STARTUP_TIMEOUT {
                    tracing::error!(
                        "Dependency '{dependency}' unavailable after {attempt} attempts ({:.0}s elapsed): {err}",
                        start.elapsed().as_secs_f64()
                    );
                    std::process::exit(1);
                }
                tracing::warn!(
                    "Waiting for {dependency} during startup (attempt {attempt}): {err}"
                );
                tokio::time::sleep(delay).await;
                attempt += 1;
                delay = std::cmp::min(delay.saturating_mul(2), Duration::from_secs(30));
            }
        }
    }
}

pub type HealthCheck =
    Box<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

pub fn spawn_health_server(
    port: u16,
    ready_check: impl Fn() -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>>
    + Send
    + Sync
    + 'static,
) {
    spawn_health_server_with_liveness(
        port,
        Box::new(ready_check),
        Box::new(|| Box::pin(async { true })),
    );
}

/// Like [`spawn_health_server`], but `/live` fails when `live_check` does, so
/// Kubernetes restarts a process that is up but can no longer recover itself.
pub fn spawn_health_server_with_liveness(
    port: u16,
    ready_check: HealthCheck,
    live_check: HealthCheck,
) {
    spawn_health_server_with_checks(port, ready_check, live_check, Vec::new());
}

/// Like [`spawn_health_server_with_liveness`], plus extra checks served at
/// their own paths (200 when the check passes, 503 otherwise) for monitoring.
pub fn spawn_health_server_with_checks(
    port: u16,
    ready_check: HealthCheck,
    live_check: HealthCheck,
    extra_checks: Vec<(&'static str, HealthCheck)>,
) {
    use axum::{Router, extract::State, http::StatusCode, routing::get};

    #[derive(Clone)]
    struct Checks {
        ready: std::sync::Arc<HealthCheck>,
        live: std::sync::Arc<HealthCheck>,
    }

    fn status(ok: bool) -> StatusCode {
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        }
    }

    async fn live(State(checks): State<Checks>) -> StatusCode {
        status((checks.live)().await)
    }

    async fn ready(State(checks): State<Checks>) -> StatusCode {
        status((checks.ready)().await)
    }

    let checks = Checks {
        ready: std::sync::Arc::new(ready_check),
        live: std::sync::Arc::new(live_check),
    };
    let mut app = Router::new()
        .route("/live", get(live))
        .route("/ready", get(ready));
    for (path, check) in extra_checks {
        let check = std::sync::Arc::new(check);
        app = app.route(
            path,
            get(move || {
                let check = check.clone();
                async move { status(check().await) }
            }),
        );
    }
    let app = app.with_state(checks);

    tokio::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!("Failed to bind health server on port {port}: {e}");
                std::process::exit(1);
            }
        };
        tracing::info!("Health server listening on port {port}");
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("Health server error: {e}");
        }
    });
}

pub async fn init_s3_object_store(
    storage_config: &settings::ObjectStorage,
) -> Arc<dyn ObjectStore> {
    let mut builder = AmazonS3Builder::from_env();

    if let Some(region) = &storage_config.region {
        builder = builder.with_region(region);
    }

    if let Some(endpoint) = &storage_config.endpoint {
        builder = builder.with_endpoint(endpoint);
    }

    if let Some(allow_http) = storage_config.allow_http {
        builder = builder.with_allow_http(allow_http);
    }

    if let Some(access_key_id) = &storage_config.access_key_id {
        builder = builder.with_access_key_id(access_key_id);
    }

    if let Some(secret_access_key) = &storage_config.secret_access_key {
        builder = builder.with_secret_access_key(secret_access_key);
    }

    let store = builder
        .with_bucket_name(storage_config.bucket.clone())
        .build()
        .expect("failed to build AmazonS3");

    Arc::new(store)
}
