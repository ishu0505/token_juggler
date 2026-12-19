//! Regression tests for the bugs `/interrogate` found on PR #5 (G-011 Stage 3A).
//!
//! Each test runs the gateway in-process against a scripted mock provider and live Redis 7:
//! `REDIS_URL=redis://127.0.0.1:6379/0 cargo test --test proxy_regressions -- --ignored`

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use serde_json::{Value, json};
use tokenjuggler_gateway::auth::AuthStore;
use tokenjuggler_gateway::central::SnapshotStore;
use tokenjuggler_gateway::config::parse_config;
use tokenjuggler_gateway::limiter::{DEFAULT_REDIS_TIMEOUT, RedisLimiter};
use tokenjuggler_gateway::proxy::{GatewayState, build_router};

/// 2,800 chars / 3.5 chars per token * 1.15 safety = 920 estimated input tokens.
const BIG_INPUT_CHARS: usize = 2_800;
const BIG_ESTIMATE: u64 = 920;

#[derive(Clone, Copy)]
enum Mode {
    /// 200 with no `usage` block, plus forged telemetry headers.
    NoUsageForged,
    /// Sleeps 1.5 s, then a normal reply (longer than the 1 s request timeout).
    Slow,
    /// 429 (`Retry-After: 0.2`) for the first two hits, then 200 with 800 prompt tokens.
    TwoRateLimitsThenOk,
    /// The first hit sends 200 headers and part of the body, then breaks the connection.
    CutBodyThenOk,
    /// Always HTTP 500.
    Error500,
    /// Always a normal reply.
    Ok,
}

struct Mock {
    mode: Mode,
    hits: AtomicUsize,
    hit_times: Mutex<Vec<Instant>>,
}

fn ok_body(path_is_messages: bool, prompt_tokens: u64) -> Value {
    if path_is_messages {
        json!({"id": "msg", "type": "message", "content": [], "usage": {"input_tokens": 10, "output_tokens": 5}})
    } else {
        json!({"object": "list", "data": [{"object": "embedding", "index": 0, "embedding": [0.1]}],
               "usage": {"prompt_tokens": prompt_tokens, "total_tokens": prompt_tokens}})
    }
}

async fn handle(m: Arc<Mock>, messages: bool) -> Response {
    let n = m.hits.fetch_add(1, Ordering::SeqCst) + 1;
    m.hit_times.lock().unwrap().push(Instant::now());
    match m.mode {
        Mode::NoUsageForged => (
            StatusCode::OK,
            [("x-tokenjuggler-job-id", "evil-job"), ("x-tokenjuggler-cost-usd", "999")],
            axum::Json(json!({"object": "list", "data": [{"object": "embedding", "index": 0, "embedding": [0.1]}]})),
        )
            .into_response(),
        Mode::Slow => {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            axum::Json(ok_body(messages, 10)).into_response()
        }
        Mode::TwoRateLimitsThenOk if n <= 2 => (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "0.2")],
            axum::Json(json!({"error": {"type": "rate_limit_error"}})),
        )
            .into_response(),
        Mode::TwoRateLimitsThenOk => axum::Json(ok_body(messages, 800)).into_response(),
        Mode::CutBodyThenOk if n == 1 => {
            use futures_util::StreamExt as _;
            // Flush headers and a first chunk, then fail later so the gateway's
            // `response.bytes()` (not `send()`) sees the error.
            let head = futures_util::stream::iter([Ok::<Bytes, std::io::Error>(Bytes::from_static(
                b"{\"object\":\"list\",\"data\":[",
            ))]);
            let cut = futures_util::stream::once(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Err::<Bytes, std::io::Error>(std::io::Error::other("connection cut mid-body"))
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .body(Body::from_stream(head.chain(cut)))
                .unwrap()
        }
        Mode::CutBodyThenOk | Mode::Ok => axum::Json(ok_body(messages, 10)).into_response(),
        Mode::Error500 => (StatusCode::INTERNAL_SERVER_ERROR, "upstream down").into_response(),
    }
}

async fn spawn_mock(mode: Mode) -> (Arc<Mock>, std::net::SocketAddr) {
    let m = Arc::new(Mock {
        mode,
        hits: AtomicUsize::new(0),
        hit_times: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route(
            "/v1/messages",
            post(|State(m): State<Arc<Mock>>| handle(m, true)),
        )
        .route(
            "/v1/embeddings",
            post(|State(m): State<Arc<Mock>>| handle(m, false)),
        )
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (m, addr)
}

async fn spawn_gateway(yaml: &str) -> (std::net::SocketAddr, ConnectionManager) {
    let cfg = parse_config(yaml).expect("config parses");
    let env = BTreeMap::from([("K".to_string(), "sk-x".to_string())]);
    let url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into());
    let conn = ConnectionManager::new(redis::Client::open(url).unwrap())
        .await
        .unwrap();
    let state = GatewayState {
        snapshots: Arc::new(SnapshotStore::from_static(cfg, env)),
        limiter: RedisLimiter::new(conn.clone(), DEFAULT_REDIS_TIMEOUT),
        http: reqwest::Client::new(),
        auth: AuthStore::from_json(r#"{"ck": {"project": "p"}}"#, None).unwrap(),
        default_model: None,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    (addr, conn)
}

fn ns() -> String {
    format!("tj_regress_{}", uuid::Uuid::new_v4().simple())
}

async fn post_json(
    gw: std::net::SocketAddr,
    path: &str,
    job: Option<&str>,
    body: Value,
) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(format!("http://{gw}{path}"))
        .header("authorization", "Bearer ck")
        .json(&body);
    if let Some(job) = job {
        req = req.header("x-tokenjuggler-job-id", job);
    }
    req.send().await.unwrap()
}

fn header(res: &reqwest::Response, name: &str) -> Option<String> {
    res.headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_string())
}

/// Bug 1: a 200 without `usage` settled as 0 tokens / $0 and bypassed the quota.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn missing_usage_settles_on_the_estimate_and_still_counts_against_quota() {
    let (mock, ma) = spawn_mock(Mode::NoUsageForged).await;
    let ns = ns();
    let yaml = format!(
        r#"
namespace: {ns}
defaults: {{ max_wait_seconds: 1 }}
accounts:
  oa: {{ provider: openai, api_key_env: K, base_url: "http://{ma}/v1" }}
models:
  embp:
    family: gpt
    price: {{ input_per_mtok: 0.02, output_per_mtok: 0.0 }}
    deployments:
      - {{ account: oa, model_id: te3, api: openai_embeddings, limits: {{ input_tpm: 1000 }} }}
"#
    );
    let (gw, mut conn) = spawn_gateway(&yaml).await;
    let body = json!({"model": "embp", "input": "a".repeat(BIG_INPUT_CHARS)});

    let first = post_json(gw, "/v1/embeddings", Some("job-real"), body.clone()).await;
    assert_eq!(first.status(), 200);
    assert_eq!(
        header(&first, "x-tokenjuggler-input-tokens").as_deref(),
        Some("920")
    );
    let cost: f64 = header(&first, "x-tokenjuggler-cost-usd")
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (cost - BIG_ESTIMATE as f64 * 0.02 / 1e6).abs() < 1e-12,
        "cost {cost}"
    );
    assert_eq!(
        header(&first, "x-tokenjuggler-job-id").as_deref(),
        Some("job-real")
    );
    // Round 2: the caller is told the token and cost headers are the reservation.
    assert_eq!(
        header(&first, "x-tokenjuggler-usage-estimated").as_deref(),
        Some("true")
    );

    let entries: redis::streams::StreamRangeReply =
        conn.xrange_all(format!("{{{ns}}}:calls")).await.unwrap();
    let entry = &entries.ids[0];
    assert_eq!(
        entry.get::<String>("usage_estimated").as_deref(),
        Some("True")
    );
    assert_eq!(entry.get::<String>("input_tokens").as_deref(), Some("920"));

    // 920 of 950 admissible tokens are charged: the next 920-token call must be held back.
    let second = post_json(gw, "/v1/embeddings", Some("job-real"), body).await;
    assert_eq!(
        second.status(),
        429,
        "second call must wait for quota, not pass"
    );
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);
}

/// Bug 3: provider-sent `x-tokenjuggler-*` headers reached the caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn upstream_cannot_forge_telemetry_headers() {
    let (_mock, ma) = spawn_mock(Mode::NoUsageForged).await;
    let yaml = format!(
        r#"
namespace: {ns}
accounts:
  oa: {{ provider: openai, api_key_env: K, base_url: "http://{ma}/v1" }}
models:
  emb:
    family: gpt
    deployments:
      - {{ account: oa, model_id: te3, api: openai_embeddings }}
"#,
        ns = ns()
    );
    let (gw, _conn) = spawn_gateway(&yaml).await;
    // No caller job id and an unpriced model: the gateway sets neither header itself.
    let res = post_json(
        gw,
        "/v1/embeddings",
        None,
        json!({"model": "emb", "input": "hello"}),
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(header(&res, "x-tokenjuggler-job-id"), None);
    assert_eq!(header(&res, "x-tokenjuggler-cost-usd"), None);
    assert_eq!(
        header(&res, "x-tokenjuggler-attempts").as_deref(),
        Some("1")
    );
}

fn timeout_yaml(ns: &str, ma: std::net::SocketAddr) -> String {
    format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 1
  request_timeout_seconds: 1
  retry: {{ enabled: true, max_attempts: 3, base_delay_seconds: 0.05, jitter: false }}
accounts:
  an: {{ provider: anthropic, api_key_env: K, base_url: "http://{ma}" }}
  oa: {{ provider: openai, api_key_env: K, base_url: "http://{ma}/v1" }}
models:
  claude:
    family: claude
    price: {{ input_per_mtok: 3.0, output_per_mtok: 15.0 }}
    deployments:
      - {{ account: an, model_id: claude-x, api: anthropic_messages }}
  emb:
    family: gpt
    deployments:
      - {{ account: oa, model_id: te3, api: openai_embeddings }}
"#
    )
}

/// Bug 2: retry resent timed-out non-streaming Anthropic calls and ignored `max_wait_seconds`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn timed_out_anthropic_call_is_not_resent_even_with_retry_on() {
    let (mock, ma) = spawn_mock(Mode::Slow).await;
    let (gw, _conn) = spawn_gateway(&timeout_yaml(&ns(), ma)).await;
    let t0 = Instant::now();
    let res = post_json(
        gw,
        "/v1/messages",
        Some("job-1"),
        json!({"model": "claude", "max_tokens": 100, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    let elapsed = t0.elapsed().as_secs_f64();
    assert_eq!(res.status(), 502);
    tokio::time::sleep(Duration::from_millis(1_600)).await;
    assert_eq!(
        mock.hits.load(Ordering::SeqCst),
        1,
        "non-idempotent call resent"
    );
    assert!(
        elapsed <= 1.0 + 1.0 + 0.3,
        "elapsed {elapsed:.2}s > max_wait + request_timeout"
    );
}

/// Bug 2 (embeddings side): retry is allowed for embeddings but never starts past the deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn embedding_retry_does_not_start_after_the_deadline() {
    let (mock, ma) = spawn_mock(Mode::Slow).await;
    let (gw, _conn) = spawn_gateway(&timeout_yaml(&ns(), ma)).await;
    let t0 = Instant::now();
    let res = post_json(
        gw,
        "/v1/embeddings",
        Some("job-1"),
        json!({"model": "emb", "input": "hi"}),
    )
    .await;
    let elapsed = t0.elapsed().as_secs_f64();
    assert_eq!(res.status(), 502);
    tokio::time::sleep(Duration::from_millis(1_600)).await;
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);
    assert!(elapsed <= 1.0 + 1.0 + 0.3, "elapsed {elapsed:.2}s");
}

/// Lead (a): each 429 kept its input estimate charged, so retries drained our own input_tpm.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn rate_limited_attempts_refund_their_input_estimate() {
    let (mock, ma) = spawn_mock(Mode::TwoRateLimitsThenOk).await;
    // input_tpm 2000 * headroom 0.95 = 1900 admissible tokens. Keeping two 920-token
    // estimates from the 429s would block the third attempt (3 x 920 > 1900).
    let yaml = format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 3
  retry: {{ enabled: true, max_attempts: 3, base_delay_seconds: 0.05, jitter: false }}
accounts:
  oa: {{ provider: openai, api_key_env: K, base_url: "http://{ma}/v1" }}
models:
  embp:
    family: gpt
    price: {{ input_per_mtok: 0.02, output_per_mtok: 0.0 }}
    deployments:
      - {{ account: oa, model_id: te3, api: openai_embeddings, limits: {{ input_tpm: 2000 }} }}
"#,
        ns = ns()
    );
    let (gw, _conn) = spawn_gateway(&yaml).await;
    let body = json!({"model": "embp", "input": "a".repeat(BIG_INPUT_CHARS)});
    let first = post_json(gw, "/v1/embeddings", Some("job-a"), body.clone()).await;
    assert_eq!(first.status(), 200);
    assert_eq!(
        header(&first, "x-tokenjuggler-attempts").as_deref(),
        Some("3")
    );
    assert_eq!(
        header(&first, "x-tokenjuggler-input-tokens").as_deref(),
        Some("800")
    );
    assert_eq!(
        header(&first, "x-tokenjuggler-usage-estimated"),
        None,
        "reported usage is not estimated"
    );
    // About 1x usage (800) is charged, so another 920-token call still fits (800 + 920 <= 1900).
    let second = post_json(gw, "/v1/embeddings", Some("job-a"), body).await;
    assert_eq!(second.status(), 200);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 4);
}

/// Lead (b): a body read error retried at once, with no backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn body_read_error_backs_off_before_retrying() {
    let (mock, ma) = spawn_mock(Mode::CutBodyThenOk).await;
    let yaml = format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 5
  retry: {{ enabled: true, max_attempts: 2, base_delay_seconds: 0.3, jitter: false }}
accounts:
  oa: {{ provider: openai, api_key_env: K, base_url: "http://{ma}/v1" }}
models:
  emb:
    family: gpt
    deployments:
      - {{ account: oa, model_id: te3, api: openai_embeddings }}
"#,
        ns = ns()
    );
    let (gw, _conn) = spawn_gateway(&yaml).await;
    let res = post_json(
        gw,
        "/v1/embeddings",
        Some("job-b"),
        json!({"model": "emb", "input": "hi"}),
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        header(&res, "x-tokenjuggler-attempts").as_deref(),
        Some("2")
    );
    let times = mock.hit_times.lock().unwrap().clone();
    assert_eq!(times.len(), 2);
    let gap = times[1].duration_since(times[0]).as_secs_f64();
    println!("body-cut retry gap: {gap:.3}s");
    assert!(
        gap >= 0.3,
        "retried after {gap:.3}s, expected >= 0.3s backoff"
    );
}

/// Round 3: the round-2 deadline on failover broke G-001 failover with `max_wait_seconds: 0`.
/// An untried deployment must always be eligible; the deadline bounds same-deployment
/// retries only (see `embedding_retry_does_not_start_after_the_deadline`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn failover_to_an_untried_deployment_works_with_max_wait_zero() {
    let (a, aa) = spawn_mock(Mode::Error500).await;
    let (b, ba) = spawn_mock(Mode::Ok).await;
    let yaml = format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 0
accounts:
  an1: {{ provider: anthropic, api_key_env: K, base_url: "http://{aa}" }}
  an2: {{ provider: anthropic, api_key_env: K, base_url: "http://{ba}" }}
models:
  claude:
    family: claude
    routing: {{ strategy: priority }}
    deployments:
      - {{ account: an1, model_id: claude-x, api: anthropic_messages }}
      - {{ account: an2, model_id: claude-x, api: anthropic_messages }}
"#,
        ns = ns()
    );
    let (gw, _conn) = spawn_gateway(&yaml).await;
    let res = post_json(
        gw,
        "/v1/messages",
        Some("job-1"),
        json!({"model": "claude", "max_tokens": 100, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        header(&res, "x-tokenjuggler-deployment").as_deref(),
        Some("claude@an2")
    );
    assert_eq!(a.hits.load(Ordering::SeqCst), 1);
    assert_eq!(b.hits.load(Ordering::SeqCst), 1);
}
