//! Axum HTTP wire-API proxy with Redis Lua admission, failover, and RAII SSE settlement.

use std::collections::{BTreeSet, HashSet};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures_util::Stream;
use rand::Rng as _;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::anthropic_sse::AnthropicSseUsage;
use crate::auth::{AuthStore, CallerIdentity};
use crate::central::SnapshotStore;
use crate::config::{Family, Provider, WireApi};
use crate::estimate::{estimate_body_input_tokens, extract_usage, inject_output_cap, output_cap};
use crate::limiter::{Cost, Hold, LimiterError, RedisLimiter, lease_ms_for};
use crate::registry::Deployment;
use crate::tracking::{CallRecord, Usage, build_usage_write, cost_usd};

const ANTHROPIC_BASE: &str = "https://api.anthropic.com";
const AI_STUDIO_BASE: &str = "https://generativelanguage.googleapis.com";

const DROP_REQUEST_HEADERS: [&str; 11] = [
    "host",
    "content-length",
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "x-tokenjuggler-project",
    "x-tokenjuggler-env",
    "x-tokenjuggler-profile",
    "x-tokenjuggler-task-id",
    "x-tokenjuggler-job-id",
    "connection",
];

const DROP_RESPONSE_HEADERS: [&str; 4] = [
    "transfer-encoding",
    "connection",
    "keep-alive",
    "content-length",
];

/// Shared state across all Axum gateway handlers.
#[derive(Clone)]
pub struct GatewayState {
    pub snapshots: Arc<SnapshotStore>,
    pub limiter: RedisLimiter,
    pub http: reqwest::Client,
    pub auth: AuthStore,
    pub default_model: Option<String>,
}

/// Build the Axum router serving health probes and all supported inference wire APIs.
pub fn build_router(state: GatewayState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .fallback(any(handle_proxy))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, axum::Json(json!({"status": "ok"})))
}

async fn readyz(State(state): State<GatewayState>) -> impl IntoResponse {
    let snap = state.snapshots.load();
    (
        StatusCode::OK,
        axum::Json(json!({
            "status": "ready",
            "namespace": snap.registry.config.namespace,
            "config_version": snap.version,
            "models": snap.registry.models.len(),
            "deployments": snap.registry.deployments.len(),
        })),
    )
}

/// Classify an inbound HTTP request path into `(WireApi, Option<url_model>)`.
pub fn classify_route(method: &Method, path: &str) -> Option<(WireApi, Option<String>)> {
    if method != Method::POST {
        return None;
    }
    if path.ends_with("/responses") {
        return Some((WireApi::OpenaiResponses, None));
    }
    if path.ends_with("/v1/messages") {
        return Some((WireApi::AnthropicMessages, None));
    }
    if path.ends_with("/interactions") {
        return Some((WireApi::GenaiInteractions, None));
    }
    if let Some(model) = parse_genai_model_path(path) {
        return Some((WireApi::GenaiGenerateContent, Some(model)));
    }
    None
}

fn parse_genai_model_path(path: &str) -> Option<String> {
    let (_, after) = path.split_once("/models/")?;
    let (model, action) = after.split_once(':')?;
    if model.is_empty() || action.is_empty() || model.contains('/') {
        return None;
    }
    if matches!(action, "generateContent" | "streamGenerateContent") {
        return Some(model.to_string());
    }
    None
}

fn classify_status(status: u16) -> &'static str {
    match status {
        429 => "rate_limited",
        401 | 403 | 404 => "deployment_error",
        400 | 422 => "bad_request",
        _ => "transient",
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<f64> {
    headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|&v| v.is_finite() && v > 0.0)
        .map(|v| v.min(3_600.0))
}

/// RAII guard for non-streaming requests: if Axum drops the handler future mid-flight
/// (e.g. client disconnect), spawns an async settlement so concurrency leases never leak.
struct NonStreamHoldGuard {
    limiter: RedisLimiter,
    hold: Hold,
    sent: bool,
    disarmed: bool,
}

impl NonStreamHoldGuard {
    fn new(limiter: RedisLimiter, hold: Hold) -> Self {
        Self {
            limiter,
            hold,
            sent: false,
            disarmed: false,
        }
    }

    fn mark_sent(&mut self) {
        self.sent = true;
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for NonStreamHoldGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let limiter = self.limiter.clone();
        let hold = self.hold.clone();
        let sent = self.sent;
        tokio::spawn(async move {
            let _ = limiter.settle(&hold, None, sent, None).await;
        });
    }
}

fn json_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({ "error": { "message": message.into() } })),
    )
        .into_response()
}

async fn handle_proxy(State(state): State<GatewayState>, req: Request) -> Response {
    let identity = match state.auth.authenticate(req.headers()) {
        Ok(id) => id,
        Err(msg) => return json_error(StatusCode::UNAUTHORIZED, msg),
    };

    let method = req.method().clone();
    let uri = req.uri().clone();
    let path = uri.path().to_string();
    let query = uri.query().map(str::to_string);
    let headers = req.headers().clone();

    let Some((api, url_model)) = classify_route(&method, &path) else {
        return json_error(
            StatusCode::NOT_FOUND,
            format!("tokenjuggler-gateway: unsupported route {method} {path}"),
        );
    };

    if state.snapshots.is_central() {
        let _ = state.snapshots.reload_if_changed().await;
    }

    let body_bytes = match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(err) => return json_error(StatusCode::BAD_REQUEST, format!("failed reading body: {err}")),
    };

    let body_value: Value = if body_bytes.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(v) => v,
            Err(err) => return json_error(StatusCode::BAD_REQUEST, format!("invalid JSON body: {err}")),
        }
    };

    let streaming = body_value
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || (url_model.is_some() && path.ends_with(":streamGenerateContent"));

    route_generation(
        state,
        identity,
        api,
        url_model,
        path,
        query,
        headers,
        body_value,
        streaming,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn route_generation(
    state: GatewayState,
    identity: CallerIdentity,
    api: WireApi,
    url_model: Option<String>,
    path: String,
    query: Option<String>,
    inbound_headers: HeaderMap,
    body_value: Value,
    streaming: bool,
) -> Response {
    let initial_snap = state.snapshots.load();
    let deadline =
        Instant::now() + Duration::from_secs_f64(initial_snap.registry.config.defaults.max_wait_seconds);
    let mut tried: HashSet<String> = HashSet::new();
    let mut last_error_response: Option<Response> = None;

    let body_model = body_value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    let requested_model_name = url_model.as_deref().or(body_model.as_deref());

    loop {
        let snap = state.snapshots.load();
        let cfg = &snap.registry.config;
        let Some(model) = snap
            .registry
            .resolve_model(requested_model_name, state.default_model.as_deref())
        else {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("unknown model {requested_model_name:?}"),
            );
        };

        let profile = match identity.profile.as_deref() {
            Some(name) => match cfg.profiles.get(name) {
                Some(profile) => Some(profile),
                None => return json_error(StatusCode::FORBIDDEN, "unknown inference profile"),
            },
            None => None,
        };
        let candidates: Vec<Deployment> = model.deployments.iter()
            .filter(|d| d.api == api && !tried.contains(&d.id))
            .filter(|d| profile.is_none_or(|p| p.allows(&d.id, &d.account)))
            .cloned().collect();
        if candidates.is_empty() {
            if profile.is_some() && tried.is_empty() {
                return json_error(StatusCode::FORBIDDEN, "no deployment approved by inference profile");
            }
            break;
        }

        let families: BTreeSet<Family> = candidates.iter().map(|d| d.family).collect();
        let mut input_by_family = std::collections::BTreeMap::new();
        for fam in families {
            input_by_family.insert(
                fam,
                estimate_body_input_tokens(&body_value, fam, &cfg.estimation),
            );
        }
        let body_map = body_value
            .as_object()
            .cloned()
            .unwrap_or_default();
        let costs: Vec<Cost> = candidates
            .iter()
            .map(|d| Cost {
                input_tokens: input_by_family[&d.family],
                output_tokens: output_cap(api, &body_map, d),
            })
            .collect();

        let t_acquire = Instant::now();
        let acquire_res = state
            .limiter
            .acquire(
                &snap.registry,
                identity.project.as_deref(),
                snap.version,
                &candidates,
                &costs,
                model.routing.strategy,
                &model.name,
                identity.task_id.as_deref(),
                identity.job_id.as_deref(),
            )
            .await;

        let (hold_opt, acq) = match acquire_res {
            Ok(pair) => pair,
            Err(LimiterError::ConfigChanged) => {
                if Instant::now() >= deadline {
                    return json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "central config reload timed out",
                    );
                }
                match state.snapshots.reload_if_changed().await {
                    Ok(true) => continue,
                    Ok(false) if state.snapshots.load().version != snap.version => continue,
                    Ok(false) => {
                        return json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "central config version changed but no newer config is available in Redis",
                        );
                    }
                    Err(err) => {
                        return json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            format!("central config reload failed: {err}"),
                        );
                    }
                }
            }
            Err(LimiterError::InvalidTask(msg)) => return json_error(StatusCode::BAD_REQUEST, msg),
            Err(LimiterError::Timeout(msg)) | Err(LimiterError::Redis(msg)) => {
                return json_error(StatusCode::SERVICE_UNAVAILABLE, msg);
            }
        };
        let overhead_ms = t_acquire.elapsed().as_secs_f64() * 1_000.0;

        let Some(hold) = hold_opt else {
            let now = Instant::now();
            if acq.wait_ms.is_none() || now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now).as_secs_f64();
            let wait_s = (acq.wait_ms.unwrap_or(50.0) / 1_000.0)
                .min(remaining)
                .min(0.25);
            let jitter: f64 = rand::rng().random_range(0.0..0.05);
            tokio::time::sleep(Duration::from_secs_f64(wait_s + jitter)).await;
            continue;
        };

        let dep = hold.deployment.clone();
        tried.insert(dep.id.clone());
        let mut hold_guard = NonStreamHoldGuard::new(state.limiter.clone(), hold.clone());

        let (upstream_url, upstream_headers, outbound_body) = match build_upstream_request(
            api,
            &dep,
            &path,
            query.as_deref(),
            url_model.as_deref(),
            &inbound_headers,
            &body_map,
        ) {
            Ok(parts) => parts,
            Err(msg) => {
                let _ = state.limiter.settle(&hold, None, false, None).await;
                hold_guard.disarm();
                return json_error(StatusCode::BAD_GATEWAY, msg);
            }
        };

        let started = Instant::now();
        let req_timeout = Duration::from_secs_f64(cfg.defaults.request_timeout_seconds);
        hold_guard.mark_sent();
        let upstream_res = state
            .http
            .post(&upstream_url)
            .headers(upstream_headers)
            .timeout(req_timeout)
            .body(outbound_body)
            .send()
            .await;

        let response = match upstream_res {
            Ok(r) => r,
            Err(err) => {
                settle_failure(
                    &state.limiter,
                    &hold,
                    &identity,
                    "transient",
                    &err.to_string(),
                    started,
                    overhead_ms,
                )
                .await;
                hold_guard.disarm();
                last_error_response = Some(json_error(
                    StatusCode::BAD_GATEWAY,
                    format!("upstream request failed: {err}"),
                ));
                continue;
            }
        };

        let status = response.status();
        let resp_headers = response.headers().clone();

        if status == reqwest::StatusCode::OK && streaming {
            hold_guard.disarm();
            let lease_ms = lease_ms_for(cfg.defaults.request_timeout_seconds);
            let body = build_managed_sse_body(
                response,
                state.limiter.clone(),
                hold,
                identity,
                started,
                overhead_ms,
                lease_ms,
            );
            return build_axum_response(status, &resp_headers, body);
        }

        let resp_bytes = match response.bytes().await {
            Ok(b) => b,
            Err(err) => {
                settle_failure(
                    &state.limiter,
                    &hold,
                    &identity,
                    "transient",
                    &err.to_string(),
                    started,
                    overhead_ms,
                )
                .await;
                hold_guard.disarm();
                last_error_response = Some(json_error(
                    StatusCode::BAD_GATEWAY,
                    format!("failed reading upstream response: {err}"),
                ));
                continue;
            }
        };

        if status == reqwest::StatusCode::OK {
            let parsed: Value = serde_json::from_slice(&resp_bytes).unwrap_or(Value::Null);
            let usage = extract_usage(api, &parsed);
            settle_success(
                &state.limiter,
                &hold,
                &identity,
                usage,
                started,
                overhead_ms,
                "ok",
                false,
            )
            .await;
            hold_guard.disarm();
            return build_axum_response(status, &resp_headers, Body::from(resp_bytes));
        }

        let outcome = classify_status(status.as_u16());
        settle_failure(
            &state.limiter,
            &hold,
            &identity,
            outcome,
            &format!("HTTP {}", status.as_u16()),
            started,
            overhead_ms,
        )
        .await;
        hold_guard.disarm();

        let replay = build_axum_response(status, &resp_headers, Body::from(resp_bytes));
        if outcome == "bad_request" {
            return replay;
        }
        if outcome == "rate_limited" {
            let cool_s = parse_retry_after(&resp_headers).unwrap_or(cfg.defaults.cooldown_seconds);
            let _ = state.limiter.cooldown(&cfg.namespace, &dep.id, cool_s).await;
        } else if outcome == "deployment_error" {
            let _ = state
                .limiter
                .cooldown(&cfg.namespace, &dep.id, cfg.defaults.error_cooldown_seconds)
                .await;
        }
        last_error_response = Some(replay);
    }

    if let Some(resp) = last_error_response {
        return resp;
    }
    json_error(
        StatusCode::TOO_MANY_REQUESTS,
        format!("tokenjuggler-gateway: every route for {requested_model_name:?} is at quota"),
    )
}

fn build_upstream_request(
    api: WireApi,
    dep: &Deployment,
    path: &str,
    query: Option<&str>,
    url_model: Option<&str>,
    inbound_headers: &HeaderMap,
    body_map: &serde_json::Map<String, Value>,
) -> Result<(String, reqwest::header::HeaderMap, Vec<u8>), String> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in inbound_headers {
        let lower = k.as_str().to_ascii_lowercase();
        if DROP_REQUEST_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_str().as_bytes()),
            reqwest::header::HeaderValue::from_bytes(v.as_bytes()),
        ) {
            headers.insert(name, val);
        }
    }
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );

    let (base_for_check, mut url) = match api {
        WireApi::OpenaiResponses => {
            let base = dep
                .base_url
                .as_deref()
                .unwrap_or("https://api.openai.com/v1")
                .trim_end_matches('/');
            let token = dep
                .credentials
                .api_key
                .as_deref()
                .or(dep.credentials.bearer_token.as_deref())
                .ok_or("missing OpenAI/Databricks credential")?;
            headers.insert(
                reqwest::header::AUTHORIZATION,
                reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|e| e.to_string())?,
            );
            (base, format!("{base}/responses"))
        }
        WireApi::AnthropicMessages => {
            let base = dep
                .base_url
                .as_deref()
                .unwrap_or(ANTHROPIC_BASE)
                .trim_end_matches('/');
            if dep.provider == Provider::Databricks {
                let token = dep
                    .credentials
                    .bearer_token
                    .as_deref()
                    .ok_or("missing Databricks bearer token")?;
                headers.insert(
                    reqwest::header::AUTHORIZATION,
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                        .map_err(|e| e.to_string())?,
                );
            } else {
                let key = dep
                    .credentials
                    .api_key
                    .as_deref()
                    .ok_or("missing Anthropic API key")?;
                headers.insert(
                    reqwest::header::HeaderName::from_static("x-api-key"),
                    reqwest::header::HeaderValue::from_str(key).map_err(|e| e.to_string())?,
                );
            }
            (base, format!("{base}/v1/messages"))
        }
        WireApi::GenaiInteractions => {
            let base = dep
                .base_url
                .as_deref()
                .unwrap_or(AI_STUDIO_BASE)
                .trim_end_matches('/');
            let suffix = if path.contains("/v1beta/") {
                "/v1beta/interactions"
            } else {
                "/v1/interactions"
            };
            let key = dep
                .credentials
                .api_key
                .as_deref()
                .ok_or("missing Google AI Studio API key")?;
            headers.insert(
                reqwest::header::HeaderName::from_static("x-goog-api-key"),
                reqwest::header::HeaderValue::from_str(key).map_err(|e| e.to_string())?,
            );
            (base, format!("{base}{suffix}"))
        }
        WireApi::GenaiGenerateContent => {
            let action = if path.ends_with(":streamGenerateContent") {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            let base = dep
                .base_url
                .as_deref()
                .unwrap_or(AI_STUDIO_BASE)
                .trim_end_matches('/');
            if dep.provider == Provider::Databricks {
                let token = dep
                    .credentials
                    .bearer_token
                    .as_deref()
                    .ok_or("missing Databricks bearer token")?;
                headers.insert(
                    reqwest::header::AUTHORIZATION,
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                        .map_err(|e| e.to_string())?,
                );
            } else {
                let key = dep
                    .credentials
                    .api_key
                    .as_deref()
                    .ok_or("missing Google AI Studio API key")?;
                headers.insert(
                    reqwest::header::HeaderName::from_static("x-goog-api-key"),
                    reqwest::header::HeaderValue::from_str(key).map_err(|e| e.to_string())?,
                );
            }
            (base, format!("{base}/v1beta/models/{}:{action}", dep.model_id))
        }
    };

    if let Some(q) = query
        && !q.is_empty()
    {
        url.push('?');
        url.push_str(q);
    }

    verify_same_authority(base_for_check, &url)?;

    let mut outbound = body_map.clone();
    if url_model.is_none() {
        outbound.insert("model".into(), Value::String(dep.model_id.clone()));
    }
    inject_output_cap(api, &mut outbound, dep);
    if matches!(api, WireApi::OpenaiResponses | WireApi::AnthropicMessages) {
        for (k, v) in &dep.extra_params {
            outbound.insert(k.clone(), v.clone());
        }
    }
    let bytes = serde_json::to_vec(&outbound).map_err(|e| e.to_string())?;
    Ok((url, headers, bytes))
}

fn verify_same_authority(base: &str, full: &str) -> Result<(), String> {
    let base_url = reqwest::Url::parse(base).map_err(|e| format!("invalid base_url: {e}"))?;
    let full_url = reqwest::Url::parse(full).map_err(|e| format!("invalid upstream url: {e}"))?;
    let base_prefix = base_url.path().trim_end_matches('/');
    if full_url.scheme() != base_url.scheme()
        || full_url.host_str() != base_url.host_str()
        || full_url.port_or_known_default() != base_url.port_or_known_default()
        || full_url.username() != base_url.username()
        || (!base_prefix.is_empty() && !full_url.path().starts_with(base_prefix))
    {
        return Err("upstream URL authority or prefix mismatch (SSRF blocked)".into());
    }
    Ok(())
}

fn build_axum_response(
    status: reqwest::StatusCode,
    upstream_headers: &reqwest::header::HeaderMap,
    body: Body,
) -> Response {
    let mut builder = Response::builder().status(status.as_u16());
    for (k, v) in upstream_headers {
        let lower = k.as_str().to_ascii_lowercase();
        if DROP_RESPONSE_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_str().as_bytes()),
            HeaderValue::from_bytes(v.as_bytes()),
        ) {
            builder = builder.header(name, val);
        }
    }
    builder
        .body(body)
        .unwrap_or_else(|_| json_error(StatusCode::INTERNAL_SERVER_ERROR, "response build error"))
}

#[allow(clippy::too_many_arguments)]
async fn settle_success(
    limiter: &RedisLimiter,
    hold: &Hold,
    identity: &CallerIdentity,
    usage: Usage,
    started: Instant,
    overhead_ms: f64,
    outcome: &str,
    estimated: bool,
) {
    let dep = &hold.deployment;
    let rec = CallRecord {
        project: identity.project.clone(),
        model: dep.model.clone(),
        deployment: dep.id.clone(),
        provider: dep.provider.as_str().to_string(),
        outcome: outcome.to_string(),
        usage,
        cost_usd: cost_usd(dep.price.as_ref(), usage),
        latency_ms: started.elapsed().as_secs_f64() * 1_000.0,
        overhead_ms,
        job_id: hold.job_id.clone(),
        task_id: hold.task_id.clone(),
        usage_estimated: estimated,
        error: String::new(),
        at: CallRecord::now_unix_secs(),
    };
    let write = build_usage_write(&hold.namespace, &rec);
    let _ = limiter
        .settle(
            hold,
            Some(Cost {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
            }),
            true,
            Some(&write),
        )
        .await;
}

async fn settle_failure(
    limiter: &RedisLimiter,
    hold: &Hold,
    identity: &CallerIdentity,
    outcome: &str,
    error: &str,
    started: Instant,
    overhead_ms: f64,
) {
    let dep = &hold.deployment;
    let rec = CallRecord {
        project: identity.project.clone(),
        model: dep.model.clone(),
        deployment: dep.id.clone(),
        provider: dep.provider.as_str().to_string(),
        outcome: outcome.to_string(),
        usage: Usage::default(),
        cost_usd: None,
        latency_ms: started.elapsed().as_secs_f64() * 1_000.0,
        overhead_ms,
        job_id: hold.job_id.clone(),
        task_id: hold.task_id.clone(),
        usage_estimated: false,
        error: error.to_string(),
        at: CallRecord::now_unix_secs(),
    };
    let write = build_usage_write(&hold.namespace, &rec);
    let _ = limiter.settle(hold, None, true, Some(&write)).await;
}

/// RAII settlement guard for streaming SSE responses: settles exactly once on stream
/// exhaustion, upstream error, or client disconnect (drop), and stops lease renewal.
struct StreamGuard {
    settled: AtomicBool,
    limiter: RedisLimiter,
    hold: Hold,
    identity: CallerIdentity,
    started: Instant,
    overhead_ms: f64,
    renew_task: Option<JoinHandle<()>>,
    anthropic_usage: Option<AnthropicSseUsage>,
}

impl StreamGuard {
    fn trigger_settle(&mut self, outcome: &'static str) {
        if self.settled.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(handle) = self.renew_task.take() {
            handle.abort();
        }
        let limiter = self.limiter.clone();
        let hold = self.hold.clone();
        let identity = self.identity.clone();
        let started = self.started;
        let overhead_ms = self.overhead_ms;
        let actual = self.anthropic_usage.as_ref().and_then(AnthropicSseUsage::actual);
        let usage = actual.unwrap_or(Usage {
            input_tokens: hold.cost.input_tokens,
            output_tokens: hold.cost.output_tokens,
            reasoning_tokens: 0,
            cached_input_tokens: 0,
        });
        tokio::spawn(async move {
            settle_success(
                &limiter,
                &hold,
                &identity,
                usage,
                started,
                overhead_ms,
                outcome,
                actual.is_none(),
            )
            .await;
        });
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.trigger_settle("interrupted");
    }
}

struct ManagedSseStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    guard: StreamGuard,
}

impl Stream for ManagedSseStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) => {
                if let Some(usage) = &mut self.guard.anthropic_usage {
                    usage.feed(&chunk);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                self.guard.trigger_settle("stream_error");
                Poll::Ready(Some(Err(std::io::Error::other(err))))
            }
            Poll::Ready(None) => {
                self.guard.trigger_settle("ok");
                Poll::Ready(None)
            }
        }
    }
}

fn build_managed_sse_body(
    response: reqwest::Response,
    limiter: RedisLimiter,
    hold: Hold,
    identity: CallerIdentity,
    started: Instant,
    overhead_ms: f64,
    lease_ms: u64,
) -> Body {
    let anthropic_usage =
        (hold.deployment.api == WireApi::AnthropicMessages).then(AnthropicSseUsage::default);
    let conc_keys = hold.all_concurrency_keys();
    let renew_task = if !conc_keys.is_empty() {
        let renew_limiter = limiter.clone();
        let member = hold.request_id.clone();
        let interval = Duration::from_millis((lease_ms / 3).max(5_000));
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                match renew_limiter.renew(&conc_keys, &member, lease_ms).await {
                    Ok(true) => {}
                    _ => break,
                }
            }
        }))
    } else {
        None
    };

    let stream = ManagedSseStream {
        inner: Box::pin(response.bytes_stream()),
        guard: StreamGuard {
            settled: AtomicBool::new(false),
            limiter,
            hold,
            identity,
            started,
            overhead_ms,
            renew_task,
            anthropic_usage,
        },
    };
    Body::from_stream(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_route_matches_all_four_wire_apis() {
        assert_eq!(
            classify_route(&Method::POST, "/v1/responses"),
            Some((WireApi::OpenaiResponses, None))
        );
        assert_eq!(
            classify_route(&Method::POST, "/v1/messages"),
            Some((WireApi::AnthropicMessages, None))
        );
        assert_eq!(
            classify_route(&Method::POST, "/v1/interactions"),
            Some((WireApi::GenaiInteractions, None))
        );
        assert_eq!(
            classify_route(&Method::POST, "/v1beta/models/gemini-2.5-flash:streamGenerateContent"),
            Some((
                WireApi::GenaiGenerateContent,
                Some("gemini-2.5-flash".into())
            ))
        );
        assert_eq!(classify_route(&Method::GET, "/v1/responses"), None);
        assert_eq!(
            classify_route(&Method::POST, "/v1beta/models/gemini-2.5-flash:countTokens"),
            None
        );
    }

    #[test]
    fn ssrf_authority_and_prefix_escape_are_blocked() {
        assert!(verify_same_authority(
            "https://internal-llm.corp",
            "https://internal-llm.corp@attacker.invalid/responses"
        )
        .is_err());
        assert!(verify_same_authority(
            "https://internal-llm.corp/v1",
            "https://internal-llm.corp/v1/%2e%2e/admin/responses"
        )
        .is_err());
        assert!(verify_same_authority(
            "https://api.openai.com/v1",
            "https://api.openai.com/v1/responses"
        )
        .is_ok());
    }
}
