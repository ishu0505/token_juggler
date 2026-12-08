//! Entrypoint for `tokenjuggler-gateway`: loads YAML or central Redis config and serves Axum HTTP.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use redis::aio::ConnectionManager;
use tokenjuggler_gateway::auth::AuthStore;
use tokenjuggler_gateway::central::SnapshotStore;
use tokenjuggler_gateway::config::load_config;
use tokenjuggler_gateway::limiter::{DEFAULT_REDIS_TIMEOUT, RedisLimiter};
use tokenjuggler_gateway::proxy::{GatewayState, build_router};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "tokenjuggler_gateway=info,tower_http=info".into()),
        )
        .init();

    let env: BTreeMap<String, String> = std::env::vars().collect();
    let listen_addr: SocketAddr = env
        .get("TOKENJUGGLER_LISTEN_ADDR")
        .map(String::as_str)
        .unwrap_or("0.0.0.0:8080")
        .parse()?;

    let redis_timeout_ms: u64 = env
        .get("TOKENJUGGLER_REDIS_TIMEOUT_MS")
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_REDIS_TIMEOUT.as_millis() as u64);

    let default_project = env.get("TOKENJUGGLER_DEFAULT_PROJECT").cloned();
    let default_model = env.get("TOKENJUGGLER_DEFAULT_MODEL").cloned();

    let auth = match env.get("TOKENJUGGLER_GATEWAY_KEYS_JSON") {
        Some(raw) if !raw.trim().is_empty() => AuthStore::from_json(raw, default_project)?,
        _ => AuthStore::open(default_project),
    };

    let (snapshots, redis_url) = if let Some(cfg_path) = env.get("TOKENJUGGLER_CONFIG") {
        let cfg = load_config(cfg_path)?;
        let url = cfg
            .redis
            .resolve(&env)
            .ok_or("REDIS_URL (or config redis.url) is required for tokenjuggler-gateway")?;
        (Arc::new(SnapshotStore::from_static(cfg, env.clone())), url)
    } else {
        let url = env
            .get("REDIS_URL")
            .cloned()
            .ok_or("set TOKENJUGGLER_CONFIG or REDIS_URL + TOKENJUGGLER_NAMESPACE")?;
        let ns = env
            .get("TOKENJUGGLER_NAMESPACE")
            .map(String::as_str)
            .unwrap_or("tj");
        let client = redis::Client::open(url.as_str())?;
        let conn = ConnectionManager::new(client).await?;
        let store = SnapshotStore::connect_central(conn, ns, env.clone()).await?;
        (Arc::new(store), url)
    };

    let redis_client = redis::Client::open(redis_url.as_str())?;
    let redis_conn = ConnectionManager::new(redis_client).await?;
    let limiter = RedisLimiter::new(redis_conn, Duration::from_millis(redis_timeout_ms));

    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(128)
        .tcp_nodelay(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let state = GatewayState {
        snapshots,
        limiter,
        http,
        auth,
        default_model,
    };

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(listen_addr).await?;
    tracing::info!(%listen_addr, "tokenjuggler-gateway listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("tokenjuggler-gateway shutting down");
}
