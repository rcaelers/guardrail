use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use redis::{AsyncConnectionConfig, aio::MultiplexedConnection};
use std::time::Duration;
use uuid::Uuid;

const HOLD: &str = "guardrail::backup::hold";
const WRITERS: &str = "guardrail::backup::writers";
const REGISTER: &str = r#"
    if redis.call('EXISTS', KEYS[1]) == 1 then return 0 end
    redis.call('SADD', KEYS[2], ARGV[1])
    return 1
"#;

pub struct Writer {
    connection: MultiplexedConnection,
    token: String,
}

impl Drop for Writer {
    fn drop(&mut self) {
        let mut connection = self.connection.clone();
        let token = self.token.clone();
        tokio::spawn(async move {
            let result: redis::RedisResult<usize> = redis::cmd("SREM")
                .arg(WRITERS)
                .arg(&token)
                .query_async(&mut connection)
                .await;
            if let Err(error) = result {
                tracing::error!(%error, %token, "Could not release a backup writer");
            }
        });
    }
}

fn enabled() -> bool {
    std::env::var("GUARDRAIL_BACKUP_COORDINATION").as_deref() == Ok("true")
}

pub fn advertise(valkey_uri: &str) {
    let Ok(uid) = std::env::var("GUARDRAIL_POD_UID") else {
        return;
    };
    if !enabled() {
        return;
    }
    let client = redis::Client::open(valkey_uri).expect("Invalid backup coordination endpoint");
    tokio::spawn(async move {
        let config = AsyncConnectionConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(3)))
            .set_response_timeout(Some(Duration::from_secs(3)));
        let key = format!("guardrail::backup::ready:{uid}");
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        loop {
            interval.tick().await;
            if let Ok(mut connection) = client
                .get_multiplexed_async_connection_with_config(&config)
                .await
            {
                let _: redis::RedisResult<()> = redis::cmd("SET")
                    .arg(&key)
                    .arg("1")
                    .arg("EX")
                    .arg(45)
                    .query_async(&mut connection)
                    .await;
            }
        }
    });
}

async fn register(uri: &str, wait: bool) -> redis::RedisResult<Option<Writer>> {
    let client = redis::Client::open(uri)?;
    let config = AsyncConnectionConfig::new()
        .set_connection_timeout(Some(Duration::from_secs(3)))
        .set_response_timeout(Some(Duration::from_secs(3)));
    let mut connection = client
        .get_multiplexed_async_connection_with_config(&config)
        .await?;
    let uid = std::env::var("GUARDRAIL_POD_UID").unwrap_or_else(|_| "standalone".to_string());
    let token = format!("{uid}:{}", Uuid::new_v4());
    loop {
        let registered: bool = redis::cmd("EVAL")
            .arg(REGISTER)
            .arg(2)
            .arg(HOLD)
            .arg(WRITERS)
            .arg(&token)
            .query_async(&mut connection)
            .await?;
        if registered {
            return Ok(Some(Writer { connection, token }));
        }
        if !wait {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Wait out a backup without consuming the background job's retry budget.
pub async fn wait_for_writer(uri: &str) -> redis::RedisResult<Option<Writer>> {
    if enabled() {
        register(uri, true).await
    } else {
        Ok(None)
    }
}

pub async fn http_write_gate(
    State(valkey_uri): State<String>,
    request: Request,
    next: Next,
) -> Response {
    let read = matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && request.uri().path() != "/auth/oidc/callback";
    if read || !enabled() {
        return next.run(request).await;
    }
    let writer = match register(&valkey_uri, false).await {
        Ok(Some(writer)) => writer,
        Ok(None) => {
            return (StatusCode::SERVICE_UNAVAILABLE, "Guardrail is read-only during backup.")
                .into_response();
        }
        Err(error) => {
            tracing::error!(%error, "Could not register a writer for backup coordination");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };

    // Keep the writer registered if the client disconnects during the request.
    tokio::spawn(async move {
        let _writer = writer;
        next.run(request).await
    })
    .await
    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
