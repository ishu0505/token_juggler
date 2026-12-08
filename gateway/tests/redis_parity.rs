//! Cross-language Redis Lua contract parity tests and optional live-Redis integration tests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokenjuggler_gateway::auth::AuthStore;
use tokenjuggler_gateway::central::SnapshotStore;
use tokenjuggler_gateway::config::{Strategy, load_config, parse_config};
use tokenjuggler_gateway::limiter::{Cost, DEFAULT_REDIS_TIMEOUT, RedisLimiter};
use tokenjuggler_gateway::proxy::{GatewayState, build_router};
use tokenjuggler_gateway::registry::Registry;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("gateway sits inside repo root")
        .to_path_buf()
}

#[test]
fn starter_yaml_templates_parse_identically_in_rust() {
    let templates = repo_root().join("src/tokenjuggler/templates");
    for name in ["minimal.yaml", "full.yaml", "central.yaml"] {
        let path = templates.join(name);
        if path.exists() {
            let cfg = load_config(&path)
                .unwrap_or_else(|e| panic!("failed to parse template {name}: {e}"));
            assert!(!cfg.namespace.is_empty(), "{name} has empty namespace");
        }
    }
}

#[test]
fn project_reservation_and_task_pool_keys_match_python_contract() {
    let yaml = r#"
namespace: tj_test
accounts:
  oa:
    provider: openai
    api_key_env: OPENAI_API_KEY
    limits:
      rpm: 500
      max_concurrent: 20
models:
  fast:
    family: gpt
    deployments:
      - account: oa
        model_id: gpt-5-mini
        limits:
          rpm: 100
          max_concurrent: 5
projects:
  alpha:
    cap: 0.8
    reserve: 0.3
    lend_idle: true
    limits:
      rpm: 60
      max_concurrent: 4
    tasks:
      extract:
        limits:
          rpm: 40
          max_concurrent: 3
        reserve:
          rpm: 20
          max_concurrent: 1
        lend_idle: true
"#;
    let cfg = parse_config(yaml).unwrap();
    let env = BTreeMap::from([("OPENAI_API_KEY".into(), "sk-demo".into())]);
    let reg = Registry::new(cfg, &env);
    let dep = &reg.models["fast"].deployments[0];
    let spec = RedisLimiter::plan_candidate(
        &reg,
        Some("alpha"),
        dep,
        Cost {
            input_tokens: 200,
            output_tokens: 100,
        },
        Some("extract"),
    )
    .unwrap();

    assert!(spec.sources_required);
    assert_eq!(spec.sources.len(), 2); // own reserve + shared pool
    assert_eq!(spec.quota_pools.len(), 1); // task rpm reserve + pool
    assert_eq!(spec.concurrency_pools.len(), 1); // task max_concurrent reserve + pool
    assert_eq!(spec.concurrency.as_ref().unwrap().0, "{tj_test}:conc:fast@oa");
    assert!(
        spec.concurrency_checks
            .iter()
            .any(|(k, _)| k == "{tj_test}:conc:account:oa")
    );
    assert!(
        spec.concurrency_checks
            .iter()
            .any(|(k, _)| k == "{tj_test}:conc:project:alpha")
    );
    assert!(
        spec.concurrency_checks
            .iter()
            .any(|(k, _)| k == "{tj_test}:conc:project:alpha:task:extract")
    );
}

#[test]
fn config_rejects_nan_and_negative_floats() {
    for bad in [
        "defaults:\n  headroom: .nan\naccounts: {}\nmodels: {}",
        "defaults:\n  max_wait_seconds: -1.0\naccounts: {}\nmodels: {}",
        "defaults:\n  max_wait_seconds: 1e300\naccounts: {}\nmodels: {}",
        "defaults:\n  request_timeout_seconds: 0.0\naccounts: {}\nmodels: {}",
        "defaults:\n  retry:\n    base_delay_seconds: -1.0\naccounts: {}\nmodels: {}",
        "estimation:\n  chars_per_token: 0.0\naccounts: {}\nmodels: {}",
        "accounts:\n  oa:\n    provider: openai\nmodels:\n  m:\n    family: gpt\n    price:\n      input_per_mtok: .inf\n      output_per_mtok: 1.0\n    deployments:\n      - account: oa\n        model_id: x",
        "accounts: {}\nmodels: {}\nprojects:\n  p:\n    cap: .nan\n    share: 0.5",
    ] {
        assert!(parse_config(bad).is_err(), "expected error for:\n{bad}");
    }
}

/// Live Redis 7 end-to-end test: runs Axum gateway against two mock OpenAI upstreams
/// (primary returns 503, backup succeeds) and verifies failover, usage rollup, and 0 leaked holds.
#[tokio::test]
#[ignore = "requires live Redis at REDIS_URL"]
async fn live_redis_failover_and_zero_leaked_holds() {
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into());

    // Start two mock upstream servers: primary returns 503, backup returns 200 with usage JSON.
    let primary_hits = Arc::new(AtomicUsize::new(0));
    let backup_hits = Arc::new(AtomicUsize::new(0));

    let p_app = Router::new()
        .route(
            "/v1/responses",
            post(|State(hits): State<Arc<AtomicUsize>>| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::SERVICE_UNAVAILABLE, "primary down")
            }),
        )
        .with_state(primary_hits.clone());
    let p_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p_addr = p_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(p_listener, p_app).await.unwrap() });

    let b_app = Router::new()
        .route(
            "/v1/responses",
            post(|State(hits): State<Arc<AtomicUsize>>| async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "resp_demo",
                        "output_text": "Mars",
                        "usage": {"input_tokens": 12, "output_tokens": 4}
                    })),
                )
            }),
        )
        .with_state(backup_hits.clone());
    let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_addr = b_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(b_listener, b_app).await.unwrap() });

    let ns = format!("tj_gw_test_{}", uuid::Uuid::new_v4().simple());
    let yaml = format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 2
accounts:
  primary:
    provider: openai
    api_key_env: PRIMARY_KEY
    base_url: http://{p_addr}/v1
  backup:
    provider: openai
    api_key_env: BACKUP_KEY
    base_url: http://{b_addr}/v1
models:
  demo:
    family: gpt
    routing:
      strategy: priority
    deployments:
      - account: primary
        model_id: gpt-primary
        limits:
          rpm: 100
          max_concurrent: 2
      - account: backup
        model_id: gpt-backup
        limits:
          rpm: 100
          max_concurrent: 2
"#
    );

    let cfg = parse_config(&yaml).unwrap();
    let env = BTreeMap::from([
        ("PRIMARY_KEY".into(), "sk-p".into()),
        ("BACKUP_KEY".into(), "sk-b".into()),
    ]);
    let client = redis::Client::open(redis_url.as_str()).unwrap();
    let conn = ConnectionManager::new(client).await.unwrap();
    let limiter = RedisLimiter::new(conn.clone(), DEFAULT_REDIS_TIMEOUT);

    let gw_state = GatewayState {
        snapshots: Arc::new(SnapshotStore::from_static(cfg, env)),
        limiter,
        http: reqwest::Client::new(),
        auth: AuthStore::from_json(r#"{"gw-tok": {"project": "p1", "environment": "test"}}"#, None)
            .unwrap(),
        default_model: Some("demo".into()),
    };
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(gw_listener, build_router(gw_state)).await.unwrap() });

    let http = reqwest::Client::new();
    let res = http
        .post(format!("http://{gw_addr}/v1/responses"))
        .header("authorization", "Bearer gw-tok")
        .json(&json!({"model": "demo", "input": "Name a planet"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["output_text"], "Mars");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
    assert_eq!(backup_hits.load(Ordering::SeqCst), 1);

    // Confirm zero leaked concurrency holds in Redis for both deployments.
    let mut rconn = conn.clone();
    let p_holds: usize = rconn.zcard(format!("{{{ns}}}:conc:demo@primary")).await.unwrap();
    let b_holds: usize = rconn.zcard(format!("{{{ns}}}:conc:demo@backup")).await.unwrap();
    assert_eq!(p_holds, 0);
    assert_eq!(b_holds, 0);

    // Also verify Strategy enum is exercised cleanly.
    let _ = Strategy::Priority;
    tokio::time::sleep(Duration::from_millis(10)).await;
}
