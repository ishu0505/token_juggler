//! G-011 Stage 3A (`T-015`): batch narrative-block embedding burst through the gateway.
//!
//! A simulated OpenAI-compatible `/v1/embeddings` provider per account enforces its own
//! requests-per-second bucket and concurrency cap, and injects seeded HTTP 429s. Docu Nom
//! Nom-style callers send one caller key and one `X-TokenJuggler-Job-Id` per job. The
//! test checks pacing, 429 failover, quota accounting and per-job cost telemetry.
//! No real provider is called.
//!
//! Run (needs Redis 7):
//! `REDIS_URL=redis://127.0.0.1:6379/0 cargo test --test embeddings_burst -- --ignored --nocapture`
//! Set `TJ_EMBED_BURST_OUT=<path>` to also write the measured numbers as JSON.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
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

const PRICE_PER_MTOK: f64 = 0.02;
const PROJECT: &str = "docu_nom_nom_69";
const CALLER_KEY: &str = "docu-nom-caller-key";

/// Seeded FNV-1a so injected failures do not depend on request scheduling order.
fn fnv1a(seed: u64, text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ seed;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Provider-side token count used for the simulated `usage.prompt_tokens`.
fn provider_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

struct MockProvider {
    name: &'static str,
    api_key: &'static str,
    rps: f64,
    max_concurrent: usize,
    inject_429_per_mille: u64,
    bucket: Mutex<(f64, Instant)>,
    seen_first: Mutex<HashSet<String>>,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
    hits: AtomicUsize,
    ok: AtomicUsize,
    injected_429: AtomicUsize,
    rate_limit_429: AtomicUsize,
    concurrency_429: AtomicUsize,
    tokens_served: AtomicU64,
}

impl MockProvider {
    fn new(
        name: &'static str,
        api_key: &'static str,
        rps: f64,
        max_concurrent: usize,
        inject: u64,
    ) -> Self {
        Self {
            name,
            api_key,
            rps,
            max_concurrent,
            inject_429_per_mille: inject,
            bucket: Mutex::new((rps, Instant::now())),
            seen_first: Mutex::new(HashSet::new()),
            in_flight: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            hits: AtomicUsize::new(0),
            ok: AtomicUsize::new(0),
            injected_429: AtomicUsize::new(0),
            rate_limit_429: AtomicUsize::new(0),
            concurrency_429: AtomicUsize::new(0),
            tokens_served: AtomicU64::new(0),
        }
    }

    fn take_token(&self) -> bool {
        let mut guard = self.bucket.lock().unwrap();
        let (tokens, last) = *guard;
        let now = Instant::now();
        let refilled = (tokens + now.duration_since(last).as_secs_f64() * self.rps).min(self.rps);
        if refilled >= 1.0 {
            *guard = (refilled - 1.0, now);
            true
        } else {
            *guard = (refilled, now);
            false
        }
    }

    fn stats(&self) -> Value {
        json!({
            "hits": self.hits.load(Ordering::SeqCst),
            "ok": self.ok.load(Ordering::SeqCst),
            "injected_429": self.injected_429.load(Ordering::SeqCst),
            "provider_rate_limit_429": self.rate_limit_429.load(Ordering::SeqCst),
            "provider_concurrency_429": self.concurrency_429.load(Ordering::SeqCst),
            "peak_in_flight": self.peak_in_flight.load(Ordering::SeqCst),
            "limit_rps": self.rps,
            "limit_max_concurrent": self.max_concurrent,
            "tokens_served": self.tokens_served.load(Ordering::SeqCst),
        })
    }
}

struct InFlight<'a>(&'a AtomicUsize);
impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn too_many(reason: &str) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [("retry-after", "1")],
        axum::Json(json!({"error": {"type": "rate_limit_error", "message": reason}})),
    )
        .into_response()
}

async fn mock_embeddings(
    State(p): State<Arc<MockProvider>>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    p.hits.fetch_add(1, Ordering::SeqCst);
    let expected = format!("Bearer {}", p.api_key);
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(expected.as_str()) {
        return (StatusCode::UNAUTHORIZED, "bad provider key").into_response();
    }
    let now_in = p.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    let _guard = InFlight(&p.in_flight);
    p.peak_in_flight.fetch_max(now_in, Ordering::SeqCst);
    if now_in > p.max_concurrent {
        p.concurrency_429.fetch_add(1, Ordering::SeqCst);
        return too_many("provider concurrency limit");
    }
    if !p.take_token() {
        p.rate_limit_429.fetch_add(1, Ordering::SeqCst);
        return too_many("provider requests-per-second limit");
    }
    let inputs: Vec<String> = match &body["input"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    let key = inputs.first().cloned().unwrap_or_default();
    let first_time = p.seen_first.lock().unwrap().insert(key.clone());
    if first_time && fnv1a(7, &format!("{}:{key}", p.name)) % 1000 < p.inject_429_per_mille {
        p.injected_429.fetch_add(1, Ordering::SeqCst);
        return too_many("injected 429");
    }
    let delay_ms = 15 + fnv1a(11, &key) % 21;
    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    let prompt_tokens: u64 = inputs.iter().map(|s| provider_tokens(s)).sum();
    p.tokens_served.fetch_add(prompt_tokens, Ordering::SeqCst);
    p.ok.fetch_add(1, Ordering::SeqCst);
    let data: Vec<Value> = inputs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let h = fnv1a(3, s);
            let vec: Vec<f64> = (0..8)
                .map(|d| ((h >> (d * 8)) & 0xff) as f64 / 255.0)
                .collect();
            json!({"object": "embedding", "index": i, "embedding": vec})
        })
        .collect();
    axum::Json(json!({
        "object": "list",
        "data": data,
        "model": body["model"],
        "usage": {"prompt_tokens": prompt_tokens, "total_tokens": prompt_tokens},
    }))
    .into_response()
}

async fn spawn_provider(p: Arc<MockProvider>) -> std::net::SocketAddr {
    let app = Router::new()
        .route("/v1/embeddings", post(mock_embeddings))
        .with_state(p);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// Deterministic narrative block text (paragraph / note / disclosure-like), 280-620 chars.
fn narrative_block(job: usize, block: usize) -> String {
    let len = 280 + (fnv1a(5, &format!("{job}:{block}")) % 341) as usize;
    let mut text = format!("job{job:02}-blk{block:03}: The lessee shall disclose ");
    let filler = "material lease commitments, contingencies and subsequent events in the notes. ";
    while text.len() < len {
        text.push_str(filler);
    }
    text.truncate(len);
    text
}

fn percentile(values: &[f64], pct: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let rank = (v.len() - 1) as f64 * pct / 100.0;
    let (lo, hi) = (rank.floor() as usize, rank.ceil() as usize);
    let w = rank - lo as f64;
    ((v[lo] * (1.0 - w) + v[hi] * w) * 1_000.0).round() / 1_000.0
}

struct Scenario {
    name: &'static str,
    jobs: usize,
    blocks_per_job: usize,
    batch: usize,
    gateway_limits: bool,
    retry: bool,
    primary_inject: u64,
    backup_inject: u64,
}

struct ReqOutcome {
    job: String,
    status: u16,
    latency_ms: f64,
    attempts: usize,
    header_cost: f64,
    header_input_tokens: u64,
    vectors: usize,
}

async fn run_burst(redis_url: &str, sc: &Scenario) -> Value {
    let primary = Arc::new(MockProvider::new(
        "primary",
        "sk-primary",
        20.0,
        8,
        sc.primary_inject,
    ));
    let backup = Arc::new(MockProvider::new(
        "backup",
        "sk-backup",
        20.0,
        8,
        sc.backup_inject,
    ));
    let p_addr = spawn_provider(primary.clone()).await;
    let b_addr = spawn_provider(backup.clone()).await;

    let ns = format!("tj_embed_{}_{}", sc.name, uuid::Uuid::new_v4().simple());
    // Gateway limits sit at the provider limits; headroom 0.95 keeps admission under them.
    let limits = if sc.gateway_limits {
        "limits: { rps: 20, input_tpm: 2000000, max_concurrent: 8 }"
    } else {
        "limits: {}"
    };
    let retry = sc.retry;
    let yaml = format!(
        r#"
namespace: {ns}
defaults:
  max_wait_seconds: 45
  cooldown_seconds: 1
  retry: {{ enabled: {retry}, max_attempts: 3, base_delay_seconds: 0.05 }}
accounts:
  primary:
    provider: openai
    api_key_env: PRIMARY_EMBED_KEY
    base_url: http://{p_addr}/v1
  backup:
    provider: openai
    api_key_env: BACKUP_EMBED_KEY
    base_url: http://{b_addr}/v1
models:
  narrative-embed:
    family: gpt
    price: {{ input_per_mtok: {PRICE_PER_MTOK}, output_per_mtok: 0.0 }}
    routing: {{ strategy: priority }}
    deployments:
      - account: primary
        model_id: text-embedding-3-small
        api: openai_embeddings
        {limits}
      - account: backup
        model_id: text-embedding-3-small
        api: openai_embeddings
        {limits}
profiles:
  docu-nom-embed:
    accounts: [primary, backup]
projects:
  {PROJECT}: {{}}
"#
    );
    let cfg = parse_config(&yaml).expect("scenario config parses");
    let env = BTreeMap::from([
        ("PRIMARY_EMBED_KEY".into(), "sk-primary".into()),
        ("BACKUP_EMBED_KEY".into(), "sk-backup".into()),
    ]);
    let client = redis::Client::open(redis_url).unwrap();
    let conn = ConnectionManager::new(client).await.unwrap();
    let keys = format!(
        r#"{{"{CALLER_KEY}": {{"project": "{PROJECT}", "environment": "test", "profile": "docu-nom-embed"}}}}"#
    );
    let gw_state = GatewayState {
        snapshots: Arc::new(SnapshotStore::from_static(cfg, env)),
        limiter: RedisLimiter::new(conn.clone(), DEFAULT_REDIS_TIMEOUT),
        http: reqwest::Client::builder()
            .pool_max_idle_per_host(64)
            .build()
            .unwrap(),
        auth: AuthStore::from_json(&keys, None).unwrap(),
        default_model: None,
    };
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(gw_listener, build_router(gw_state))
            .await
            .unwrap()
    });

    // Every job fires all of its batches at once: the worst-case indexing burst.
    let http = reqwest::Client::builder()
        .pool_max_idle_per_host(512)
        .build()
        .unwrap();
    let mut tasks = Vec::new();
    let wall = Instant::now();
    for job in 0..sc.jobs {
        let job_id = format!("job-{job:02}");
        for start in (0..sc.blocks_per_job).step_by(sc.batch) {
            let inputs: Vec<String> = (start..(start + sc.batch).min(sc.blocks_per_job))
                .map(|b| narrative_block(job, b))
                .collect();
            let http = http.clone();
            let job_id = job_id.clone();
            let url = format!("http://{gw_addr}/v1/embeddings");
            tasks.push(tokio::spawn(async move {
                let t0 = Instant::now();
                let res = http
                    .post(url)
                    .header("authorization", format!("Bearer {CALLER_KEY}"))
                    .header("x-tokenjuggler-job-id", &job_id)
                    .json(&json!({"model": "narrative-embed", "input": inputs, "encoding_format": "float"}))
                    .send()
                    .await
                    .expect("gateway reachable");
                let status = res.status().as_u16();
                let h = |name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
                let attempts = h("x-tokenjuggler-attempts").and_then(|v| v.parse().ok()).unwrap_or(0);
                let header_cost = h("x-tokenjuggler-cost-usd").and_then(|v| v.parse().ok()).unwrap_or(0.0);
                let header_input_tokens =
                    h("x-tokenjuggler-input-tokens").and_then(|v| v.parse().ok()).unwrap_or(0);
                let echoed_job = h("x-tokenjuggler-job-id");
                let body: Value = res.json().await.unwrap_or(Value::Null);
                if status == 200 {
                    assert_eq!(echoed_job.as_deref(), Some(job_id.as_str()), "job id echoed");
                }
                ReqOutcome {
                    job: job_id,
                    status,
                    latency_ms: t0.elapsed().as_secs_f64() * 1_000.0,
                    attempts,
                    header_cost,
                    header_input_tokens,
                    vectors: body["data"].as_array().map_or(0, Vec::len),
                }
            }));
        }
    }
    let mut outcomes = Vec::new();
    for t in tasks {
        outcomes.push(t.await.unwrap());
    }
    let wall_ms = wall.elapsed().as_secs_f64() * 1_000.0;

    // Telemetry: the `{ns}:calls` stream holds one entry per upstream attempt.
    let mut rconn = conn.clone();
    let stream_key = format!("{{{ns}}}:calls");
    let entries: redis::streams::StreamRangeReply = rconn.xrange_all(&stream_key).await.unwrap();
    let mut stream_job_cost: BTreeMap<String, f64> = BTreeMap::new();
    let mut stream_job_tokens: BTreeMap<String, u64> = BTreeMap::new();
    let (mut stream_ok, mut stream_rate_limited, mut stream_missing_job) = (0, 0, 0);
    for entry in &entries.ids {
        let field = |k: &str| -> String { entry.get::<String>(k).unwrap_or_default() };
        let job = field("job_id");
        if job.is_empty() {
            stream_missing_job += 1;
        }
        match field("outcome").as_str() {
            "ok" => {
                stream_ok += 1;
                *stream_job_cost.entry(job.clone()).or_default() +=
                    field("cost_usd").parse::<f64>().unwrap_or(0.0);
                *stream_job_tokens.entry(job).or_default() +=
                    field("input_tokens").parse::<u64>().unwrap_or(0);
            }
            "rate_limited" => stream_rate_limited += 1,
            _ => {}
        }
    }

    // Quota accounting: the daily usage rollups must hold the provider-reported tokens.
    let rollup_keys: Vec<String> = rconn
        .keys(format!("{{{ns}}}:u:{PROJECT}:*:day:*"))
        .await
        .unwrap();
    let mut rollup_input_tokens = 0_u64;
    let mut rollup_cost_micro = 0_i64;
    for k in &rollup_keys {
        let v: Option<u64> = rconn.hget(k, "input_tokens").await.unwrap();
        rollup_input_tokens += v.unwrap_or(0);
        let c: Option<i64> = rconn.hget(k, "cost_micro_usd").await.unwrap();
        rollup_cost_micro += c.unwrap_or(0);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut leaked = 0_usize;
    for dep in ["narrative-embed@primary", "narrative-embed@backup"] {
        let n: usize = rconn.zcard(format!("{{{ns}}}:conc:{dep}")).await.unwrap();
        leaked += n;
    }

    let requests = outcomes.len();
    let ok: Vec<&ReqOutcome> = outcomes.iter().filter(|o| o.status == 200).collect();
    let caller_429 = outcomes.iter().filter(|o| o.status == 429).count();
    let caller_other_errors = requests - ok.len() - caller_429;
    let latencies: Vec<f64> = outcomes.iter().map(|o| o.latency_ms).collect();
    let mut header_job_cost: BTreeMap<String, f64> = BTreeMap::new();
    for o in &ok {
        *header_job_cost.entry(o.job.clone()).or_default() += o.header_cost;
    }
    let provider_tokens_total =
        primary.tokens_served.load(Ordering::SeqCst) + backup.tokens_served.load(Ordering::SeqCst);
    let header_tokens_total: u64 = ok.iter().map(|o| o.header_input_tokens).sum();
    let total_cost: f64 = stream_job_cost.values().sum();
    let round9 = |x: f64| (x * 1e9).round() / 1e9;

    json!({
        "scenario": sc.name,
        "workload": {
            "jobs": sc.jobs,
            "blocks_per_job": sc.blocks_per_job,
            "batch_size": sc.batch,
            "requests": requests,
            "blocks": sc.jobs * sc.blocks_per_job,
            "gateway_limits_per_deployment": if sc.gateway_limits { json!({"rps": 20, "input_tpm": 2_000_000, "max_concurrent": 8, "headroom": 0.95}) } else { json!(null) },
            "injected_first_hit_429_per_mille": {"primary": sc.primary_inject, "backup": sc.backup_inject},
            "retry": {"enabled": sc.retry, "max_attempts": 3},
            "cooldown_seconds": 1,
            "max_wait_seconds": 45,
        },
        "caller": {
            "ok": ok.len(),
            "unhandled_429": caller_429,
            "other_errors": caller_other_errors,
            "vectors_returned": ok.iter().map(|o| o.vectors).sum::<usize>(),
            "failed_over_or_retried": ok.iter().filter(|o| o.attempts > 1).count(),
            "max_attempts_seen": ok.iter().map(|o| o.attempts).max().unwrap_or(0),
            "wall_ms": (wall_ms * 1000.0).round() / 1000.0,
            "p50_ms": percentile(&latencies, 50.0),
            "p95_ms": percentile(&latencies, 95.0),
            "p99_ms": percentile(&latencies, 99.0),
        },
        "providers": {"primary": primary.stats(), "backup": backup.stats()},
        "telemetry": {
            "stream_entries": entries.ids.len(),
            "stream_ok": stream_ok,
            "stream_rate_limited": stream_rate_limited,
            "stream_entries_missing_job_id": stream_missing_job,
            "jobs_with_cost": stream_job_cost.len(),
            "per_job_cost_usd": stream_job_cost.iter().map(|(k, v)| (k.clone(), json!(round9(*v)))).collect::<serde_json::Map<_, _>>(),
            "per_job_cost_matches_headers": stream_job_cost.iter().all(|(k, v)| (header_job_cost.get(k).copied().unwrap_or(-1.0) - v).abs() < 1e-8),
            "per_job_input_tokens": stream_job_tokens,
            "total_cost_usd": round9(total_cost),
            "expected_cost_usd": round9(provider_tokens_total as f64 * PRICE_PER_MTOK / 1e6),
        },
        "quota_accounting": {
            "provider_reported_input_tokens": provider_tokens_total,
            "header_input_tokens": header_tokens_total,
            "redis_rollup_input_tokens": rollup_input_tokens,
            "redis_rollup_cost_micro_usd": rollup_cost_micro,
            "leaked_concurrency_holds": leaked,
        },
    })
}

fn write_out(results: &[Value]) {
    if let Ok(path) = std::env::var("TJ_EMBED_BURST_OUT") {
        let mut existing: serde_json::Map<String, Value> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        for r in results {
            existing.insert(r["scenario"].as_str().unwrap().to_string(), r.clone());
        }
        std::fs::write(
            &path,
            serde_json::to_string_pretty(&Value::Object(existing)).unwrap(),
        )
        .unwrap();
    }
}

fn redis_url() -> String {
    std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".into())
}

/// Hard gate: 0 unhandled 429s, per-job cost telemetry, exact quota accounting, 0 leaked holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn embedding_burst_paced_with_429_failover_and_per_job_cost() {
    let sc = Scenario {
        name: "paced_burst",
        jobs: 16,
        blocks_per_job: 256,
        batch: 16,
        gateway_limits: true,
        retry: true,
        primary_inject: 150,
        backup_inject: 50,
    };
    let r = run_burst(&redis_url(), &sc).await;
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    write_out(std::slice::from_ref(&r));

    let requests = r["workload"]["requests"].as_u64().unwrap();
    assert_eq!(requests, 256);
    assert_eq!(
        r["caller"]["unhandled_429"], 0,
        "no 429 may reach the caller"
    );
    assert_eq!(r["caller"]["other_errors"], 0);
    assert_eq!(r["caller"]["ok"], requests);
    assert_eq!(r["caller"]["vectors_returned"], 16 * 256);
    let injected = r["providers"]["primary"]["injected_429"].as_u64().unwrap()
        + r["providers"]["backup"]["injected_429"].as_u64().unwrap();
    assert!(injected > 0, "the burst must exercise injected 429s");
    assert!(r["caller"]["failed_over_or_retried"].as_u64().unwrap() > 0);
    // Pacing: the gateway kept each simulated provider under its concurrency cap.
    for p in ["primary", "backup"] {
        assert!(
            r["providers"][p]["peak_in_flight"].as_u64().unwrap() <= 8,
            "{p} over concurrency cap"
        );
        assert_eq!(
            r["providers"][p]["provider_concurrency_429"], 0,
            "{p} concurrency 429"
        );
    }
    // Per-job cost telemetry: every job has a priced cost in the calls stream, matching headers.
    let t = &r["telemetry"];
    assert_eq!(t["jobs_with_cost"], 16);
    assert_eq!(t["stream_ok"], requests);
    assert_eq!(t["stream_entries_missing_job_id"], 0);
    assert_eq!(t["per_job_cost_matches_headers"], true);
    assert!(
        (t["total_cost_usd"].as_f64().unwrap() - t["expected_cost_usd"].as_f64().unwrap()).abs()
            < 1e-8
    );
    // Quota accounting settles reservations to provider-reported usage.
    let q = &r["quota_accounting"];
    assert_eq!(
        q["redis_rollup_input_tokens"],
        q["provider_reported_input_tokens"]
    );
    assert_eq!(
        q["header_input_tokens"],
        q["provider_reported_input_tokens"]
    );
    assert_eq!(q["leaked_concurrency_holds"], 0);
}

/// Control: the same burst without gateway limits overruns the simulated provider.
/// It shows that the paced result above comes from gateway admission, not a lenient mock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn embedding_burst_without_gateway_limits_overruns_provider() {
    let sc = Scenario {
        name: "unpaced_control",
        jobs: 16,
        blocks_per_job: 256,
        batch: 16,
        gateway_limits: false,
        retry: true,
        primary_inject: 0,
        backup_inject: 0,
    };
    let r = run_burst(&redis_url(), &sc).await;
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    write_out(std::slice::from_ref(&r));
    let provider_429: u64 = ["primary", "backup"]
        .iter()
        .map(|p| {
            r["providers"][p]["provider_rate_limit_429"]
                .as_u64()
                .unwrap()
                + r["providers"][p]["provider_concurrency_429"]
                    .as_u64()
                    .unwrap()
        })
        .sum();
    assert!(
        provider_429 > 0,
        "an unpaced burst should hit provider limits"
    );
    assert_eq!(r["quota_accounting"]["leaked_concurrency_holds"], 0);
}

/// Measurement only: the paced burst with same-deployment retry off (the gateway default).
/// A request whose primary and backup both return 429 then reaches the caller.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires live Redis at REDIS_URL"]
async fn embedding_burst_paced_without_retry_measurement() {
    let sc = Scenario {
        name: "paced_no_retry",
        jobs: 16,
        blocks_per_job: 256,
        batch: 16,
        gateway_limits: true,
        retry: false,
        primary_inject: 150,
        backup_inject: 50,
    };
    let r = run_burst(&redis_url(), &sc).await;
    println!("{}", serde_json::to_string_pretty(&r["caller"]).unwrap());
    write_out(std::slice::from_ref(&r));
    assert_eq!(r["quota_accounting"]["leaked_concurrency_holds"], 0);
    assert_eq!(r["caller"]["other_errors"], 0);
}

#[test]
fn docu_nom_embeddings_example_routes_both_deployments() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../examples/docu_nom_nom_69.embeddings.yaml");
    let cfg = tokenjuggler_gateway::config::load_config(&path).expect("example parses");
    assert!(cfg.defaults.retry.enabled);
    let env = BTreeMap::from([
        ("OPENAI_EMBED_API_KEY".into(), "sk-a".into()),
        ("OPENAI_EMBED_BACKUP_API_KEY".into(), "sk-b".into()),
    ]);
    let reg = tokenjuggler_gateway::registry::Registry::new(cfg, &env);
    let model = &reg.models["narrative-embed"];
    assert_eq!(model.deployments.len(), 2);
    for dep in &model.deployments {
        assert_eq!(dep.api, tokenjuggler_gateway::config::WireApi::OpenaiEmbeddings);
        assert_eq!(dep.model_id, "text-embedding-3-small");
    }
}
