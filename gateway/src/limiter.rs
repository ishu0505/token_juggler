//! Production Redis Lua limiter matching `tokenjuggler.limiter` & `backend.py`.
//!
//! Executes the exact `src/tokenjuggler/limiter/lua/*.lua` scripts so Rust gateway
//! replicas and pure-Python `TokenJuggler` workers share one atomic Redis quota pool.

use std::time::Duration;

use rand::Rng as _;
use redis::aio::ConnectionManager;
use redis::{AsyncCommands, Script};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::{LIMIT_KINDS, LimitUnit, Limits, Strategy, Window};
use crate::lua::{
    ACQUIRE_LUA, KeyTable, OBSERVE_LUA, RENEW_LUA, SETTLE_LUA, namespace_key, percent_encode_strict,
};
use crate::registry::{Deployment, Registry};
use crate::tracking::UsageWrite;

/// Default per-command Redis timeout so paused Redis surfaces quickly.
pub const DEFAULT_REDIS_TIMEOUT: Duration = Duration::from_millis(500);

/// Lease duration in milliseconds matching `lease_ms_for(request_timeout_seconds)`.
pub fn lease_ms_for(request_timeout_seconds: f64) -> u64 {
    let ms = (request_timeout_seconds * 1_000.0).ceil() as u64;
    ms.max(30_000)
}

/// What one call spends against rate buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl Cost {
    /// Units consumed for `unit`.
    pub fn units(self, unit: LimitUnit) -> u64 {
        match unit {
            LimitUnit::Requests => 1,
            LimitUnit::Input => self.input_tokens,
            LimitUnit::Output => self.output_tokens,
            LimitUnit::Total => self.input_tokens.saturating_add(self.output_tokens),
        }
    }
}

/// One GCRA rate bucket specification passed to `acquire.lua`.
#[derive(Debug, Clone)]
pub struct BucketSpec {
    pub key: String,
    pub per_unit_ms: f64,
    pub units: f64,
    pub window_ms: f64,
    pub label: String,
}

/// One candidate deployment's complete quota plan passed to `acquire.lua`.
#[derive(Debug, Clone)]
pub struct CandidateSpec {
    pub deployment_id: String,
    pub cooldown_key: String,
    pub buckets: Vec<(BucketSpec, LimitUnit)>,
    pub concurrency: Option<(String, u64)>,
    pub sources: Vec<Vec<(BucketSpec, LimitUnit)>>,
    pub sources_required: bool,
    pub quota_pools: Vec<Vec<(BucketSpec, LimitUnit)>>,
    pub concurrency_checks: Vec<(String, u64)>,
    pub concurrency_pools: Vec<Vec<(String, u64)>>,
}

/// Outcome of one atomic `acquire.lua` evaluation.
#[derive(Debug, Clone)]
pub struct AcquireResult {
    pub index: Option<usize>,
    pub source: Option<usize>,
    pub wait_ms: Option<f64>,
    pub reasons: Vec<String>,
    pub pool_sources: Vec<usize>,
    pub concurrency_sources: Vec<usize>,
    pub stale: bool,
}

/// Delta applied to a bucket during `settle.lua`.
#[derive(Debug, Clone)]
pub struct Adjustment {
    pub key: String,
    pub per_unit_ms: f64,
    pub delta_units: f64,
}

/// Active quota reservation held until `settle` is called once.
#[derive(Debug, Clone)]
pub struct Hold {
    pub deployment: Deployment,
    pub request_id: String,
    pub cost: Cost,
    pub buckets: Vec<(BucketSpec, LimitUnit)>,
    pub concurrency_key: Option<String>,
    pub concurrency_keys: Vec<String>,
    pub task_id: Option<String>,
    pub job_id: Option<String>,
    pub namespace: String,
}

impl Hold {
    /// All concurrency keys leased by this hold (for `renew.lua`).
    pub fn all_concurrency_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        if let Some(k) = &self.concurrency_key {
            keys.push(k.clone());
        }
        keys.extend(self.concurrency_keys.iter().cloned());
        keys
    }
}

/// Errors returned by the Redis limiter.
#[derive(Debug, Clone)]
pub enum LimiterError {
    ConfigChanged,
    InvalidTask(String),
    Redis(String),
    Timeout(String),
}

impl std::fmt::Display for LimiterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigChanged => f.write_str("central config version changed"),
            Self::InvalidTask(msg) => f.write_str(msg),
            Self::Redis(msg) => write!(f, "redis error: {msg}"),
            Self::Timeout(msg) => write!(f, "redis timeout: {msg}"),
        }
    }
}

impl std::error::Error for LimiterError {}

/// Redis-backed atomic limiter sharing the exact Python Lua scripts.
#[derive(Clone)]
pub struct RedisLimiter {
    redis: ConnectionManager,
    timeout: Duration,
}

impl RedisLimiter {
    /// Wrap a `ConnectionManager` with `timeout` per Redis script invocation.
    pub fn new(redis: ConnectionManager, timeout: Duration) -> Self {
        Self { redis, timeout }
    }

    /// Build a candidate plan matching `Limiter.plan()` in Python.
    pub fn plan_candidate(
        registry: &Registry,
        project: Option<&str>,
        dep: &Deployment,
        cost: Cost,
        task_id: Option<&str>,
    ) -> Result<CandidateSpec, LimiterError> {
        let ns = &registry.config.namespace;
        let headroom = registry.config.defaults.headroom;

        let mut buckets = scope_buckets(
            ns,
            &format!("d:{}", dep.id),
            &dep.id,
            &dep.limits,
            1.0,
            headroom,
            cost,
            dep.window,
        );
        if let Some(acc_limits) = &dep.account_limits {
            buckets.extend(scope_buckets(
                ns,
                &format!("a:{}", dep.account),
                &format!("account {}", dep.account),
                acc_limits,
                1.0,
                headroom,
                cost,
                dep.window,
            ));
        }
        if let (Some(proj_name), Some(quota)) = (project, registry.project_quota(project, &dep.id))
            && let Some(cap) = quota.cap
        {
            buckets.extend(scope_buckets(
                ns,
                &format!("p:{proj_name}:{}", dep.id),
                &format!("project {proj_name} cap on {}", dep.id),
                &dep.limits,
                cap,
                headroom,
                cost,
                dep.window,
            ));
        }

        let sources = plan_sources(registry, project, dep, headroom, cost);
        let (task_buckets, quota_pools, mut checks, conc_pools) =
            plan_task_quotas(registry, project, cost, task_id)?;
        buckets.extend(task_buckets);

        if let Some(acc_limits) = &dep.account_limits
            && let Some(max_c) = acc_limits.max_concurrent
            && max_c > 0
        {
            checks.push((namespace_key(ns, &["conc", "account", &dep.account]), max_c));
        }
        let concurrency = dep
            .limits
            .max_concurrent
            .filter(|&c| c > 0)
            .map(|c| (namespace_key(ns, &["conc", &dep.id]), c));

        Ok(CandidateSpec {
            deployment_id: dep.id.clone(),
            cooldown_key: namespace_key(ns, &["cool", &dep.id]),
            buckets,
            concurrency,
            sources,
            sources_required: !registry.reservations(&dep.id).is_empty(),
            quota_pools,
            concurrency_checks: checks,
            concurrency_pools: conc_pools,
        })
    }

    /// Atomically select and reserve quota for the best available candidate.
    ///
    /// On a Redis client timeout, spawns an asynchronous rollback `settle.lua` for
    /// `request_id` so any late-executing `acquire.lua` cannot leave lingering holds.
    #[allow(clippy::too_many_arguments)]
    pub async fn acquire(
        &self,
        registry: &Registry,
        project: Option<&str>,
        config_version: Option<i64>,
        deployments: &[Deployment],
        costs: &[Cost],
        strategy: Strategy,
        rr_scope: &str,
        task_id: Option<&str>,
        job_id: Option<&str>,
    ) -> Result<(Option<Hold>, AcquireResult), LimiterError> {
        let mut order: Vec<usize> = (0..deployments.len()).collect();
        if strategy == Strategy::Weighted {
            order = weighted_order(deployments);
        }

        let mut planned = Vec::with_capacity(order.len());
        for &idx in &order {
            planned.push(Self::plan_candidate(
                registry,
                project,
                &deployments[idx],
                costs[idx],
                task_id,
            )?);
        }

        let ns = &registry.config.namespace;
        let request_id = Uuid::new_v4().simple().to_string();
        let lease_ms = lease_ms_for(registry.config.defaults.request_timeout_seconds);
        let mode = if strategy == Strategy::LeastUsed {
            "least"
        } else {
            "first"
        };
        let rr_key = (strategy == Strategy::RoundRobin)
            .then(|| namespace_key(ns, &["rr", rr_scope]));
        let version_key = config_version.map(|_| namespace_key(ns, &["config"]));
        let settled_key = namespace_key(ns, &["settled", &request_id]);

        let (keys, payload) = encode_acquire_payload(
            &planned,
            mode,
            rr_key.as_deref(),
            &request_id,
            lease_ms,
            version_key.as_deref(),
            config_version,
            Some(&settled_key),
        );

        let script = Script::new(ACQUIRE_LUA);
        let mut inv = script.prepare_invoke();
        for k in &keys {
            inv.key(k);
        }
        inv.arg(&payload);

        let mut conn = self.redis.clone();
        let raw_json: String = match tokio::time::timeout(self.timeout, inv.invoke_async(&mut conn)).await {
            Ok(Ok(s)) => s,
            Ok(Err(err)) => return Err(LimiterError::Redis(err.to_string())),
            Err(_) => {
                // Guard against late-completing acquire.lua after client timeout (D-002 finding):
                // asynchronously remove `request_id` from every possible concurrency key.
                let all_conc = collect_all_concurrency_keys(&planned);
                let rollback = self.clone();
                let member = request_id.clone();
                let done_key = settled_key.clone();
                tokio::spawn(async move {
                    let _ = rollback
                        .settle_raw(&[], None, &all_conc, &member, None, Some(&done_key))
                        .await;
                });
                return Err(LimiterError::Timeout(
                    "redis acquire timed out; scheduled concurrency rollback".into(),
                ));
            }
        };

        let result = decode_acquire_result(&raw_json, &planned)?;
        if result.stale {
            return Err(LimiterError::ConfigChanged);
        }
        let Some(pos) = result.index else {
            return Ok((None, result));
        };

        let winner_spec = &planned[pos];
        let winner_idx = order[pos];
        let mut buckets = winner_spec.buckets.clone();
        if let Some(src_idx) = result.source
            && let Some(group) = winner_spec.sources.get(src_idx)
        {
            buckets.extend(group.iter().cloned());
        }
        for (pi, &choice) in result.pool_sources.iter().enumerate() {
            if let Some(pool) = winner_spec.quota_pools.get(pi)
                && let Some(bucket) = pool.get(choice)
            {
                buckets.push(bucket.clone());
            }
        }
        let mut concurrency_keys: Vec<String> = winner_spec
            .concurrency_checks
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        for (pi, &choice) in result.concurrency_sources.iter().enumerate() {
            if let Some(pool) = winner_spec.concurrency_pools.get(pi)
                && let Some((k, _)) = pool.get(choice)
            {
                concurrency_keys.push(k.clone());
            }
        }

        let hold = Hold {
            deployment: deployments[winner_idx].clone(),
            request_id,
            cost: costs[winner_idx],
            buckets,
            concurrency_key: winner_spec.concurrency.as_ref().map(|(k, _)| k.clone()),
            concurrency_keys,
            task_id: task_id.map(str::to_string),
            job_id: job_id.map(str::to_string),
            namespace: ns.clone(),
        };
        Ok((Some(hold), result))
    }

    /// Settle a finished hold: adjust bucket deltas, drop concurrency leases, and record usage.
    pub async fn settle(
        &self,
        hold: &Hold,
        actual: Option<Cost>,
        sent: bool,
        usage: Option<&UsageWrite>,
    ) -> Result<(), LimiterError> {
        let mut adjustments = Vec::new();
        // Match Python `Limiter._settle`: when `sent=true` and `actual=None` (upstream failure),
        // keep input_tokens and requests charged, refunding only unproduced output_tokens.
        let effective = match (actual, sent) {
            (Some(real), _) => Some(real),
            (None, true) => Some(Cost {
                input_tokens: hold.cost.input_tokens,
                output_tokens: 0,
            }),
            (None, false) => None,
        };
        for (bucket, unit) in &hold.buckets {
            let delta = match effective {
                Some(cost) => cost.units(*unit) as f64 - bucket.units,
                None => -bucket.units,
            };
            if delta != 0.0 {
                adjustments.push(Adjustment {
                    key: bucket.key.clone(),
                    per_unit_ms: bucket.per_unit_ms,
                    delta_units: delta,
                });
            }
        }

        let done_key = namespace_key(&hold.namespace, &["settled", &hold.request_id]);
        let primary_conc = hold
            .concurrency_key
            .as_deref()
            .map(|k| (k, hold.request_id.as_str()));
        self.settle_raw(
            &adjustments,
            primary_conc,
            &hold.concurrency_keys,
            &hold.request_id,
            usage,
            Some(&done_key),
        )
        .await
    }

    async fn settle_raw(
        &self,
        adjustments: &[Adjustment],
        concurrency: Option<(&str, &str)>,
        concurrency_keys: &[String],
        member: &str,
        usage: Option<&UsageWrite>,
        settlement_key: Option<&str>,
    ) -> Result<(), LimiterError> {
        let (keys, payload) = encode_settle_payload(
            adjustments,
            concurrency,
            concurrency_keys,
            member,
            usage,
            settlement_key,
        );
        if keys.is_empty() {
            return Ok(());
        }
        let script = Script::new(SETTLE_LUA);
        let mut inv = script.prepare_invoke();
        for k in &keys {
            inv.key(k);
        }
        inv.arg(&payload);

        let mut conn = self.redis.clone();
        match tokio::time::timeout(self.timeout, inv.invoke_async::<i64>(&mut conn)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(LimiterError::Redis(err.to_string())),
            Err(_) => Err(LimiterError::Timeout("redis settle timed out".into())),
        }
    }

    /// Extend active concurrency leases for a long-running SSE stream.
    pub async fn renew(&self, keys: &[String], member: &str, lease_ms: u64) -> Result<bool, LimiterError> {
        if keys.is_empty() {
            return Ok(true);
        }
        let script = Script::new(RENEW_LUA);
        let mut inv = script.prepare_invoke();
        for k in keys {
            inv.key(k);
        }
        inv.arg(member).arg(lease_ms);

        let mut conn = self.redis.clone();
        match tokio::time::timeout(self.timeout, inv.invoke_async::<i64>(&mut conn)).await {
            Ok(Ok(v)) => Ok(v != 0),
            Ok(Err(err)) => Err(LimiterError::Redis(err.to_string())),
            Err(_) => Err(LimiterError::Timeout("redis renew timed out".into())),
        }
    }

    /// Put `dep` into cooldown for `seconds` after a 429 or deployment error.
    pub async fn cooldown(&self, namespace: &str, dep_id: &str, seconds: f64) -> Result<(), LimiterError> {
        let key = namespace_key(namespace, &["cool", dep_id]);
        let ms = ((seconds * 1_000.0) as u64).max(1);
        let mut conn = self.redis.clone();
        match tokio::time::timeout(self.timeout, conn.pset_ex::<_, _, ()>(&key, "1", ms)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(LimiterError::Redis(err.to_string())),
            Err(_) => Err(LimiterError::Timeout("redis cooldown timed out".into())),
        }
    }

    /// Write an expiring runtime observation via `observe.lua`.
    pub async fn observe(
        &self,
        key: &str,
        member: &str,
        data: Option<&Value>,
        ttl_ms: u64,
    ) -> Result<(), LimiterError> {
        let script = Script::new(OBSERVE_LUA);
        let mut inv = script.prepare_invoke();
        inv.key(key).key(format!("{key}:data"));
        let serialized = data.map(|v| v.to_string()).unwrap_or_default();
        inv.arg("write").arg(member).arg(serialized).arg(ttl_ms);

        let mut conn = self.redis.clone();
        match tokio::time::timeout(self.timeout, inv.invoke_async::<redis::Value>(&mut conn)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(err)) => Err(LimiterError::Redis(err.to_string())),
            Err(_) => Err(LimiterError::Timeout("redis observe timed out".into())),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scope_buckets(
    namespace: &str,
    scope: &str,
    label: &str,
    limits: &Limits,
    share: f64,
    headroom: f64,
    cost: Cost,
    window: Window,
) -> Vec<(BucketSpec, LimitUnit)> {
    let factor = if window == Window::Sliding { 0.5 } else { 1.0 };
    let mut out = Vec::new();
    for (name, value, window_s, unit) in limits.buckets() {
        let capacity = (value as f64) * share * headroom * factor;
        let window_ms = (window_s * 1_000) as f64;
        let per_unit = window_ms / capacity;
        let burst_ms = if per_unit < window_ms {
            window_ms
        } else {
            per_unit + 1.0
        };
        out.push((
            BucketSpec {
                key: namespace_key(namespace, &["b", scope, name]),
                per_unit_ms: per_unit,
                units: cost.units(unit) as f64,
                window_ms: burst_ms,
                label: format!("{label} {name}"),
            },
            unit,
        ));
    }
    out
}

fn plan_sources(
    registry: &Registry,
    project: Option<&str>,
    dep: &Deployment,
    headroom: f64,
    cost: Cost,
) -> Vec<Vec<(BucketSpec, LimitUnit)>> {
    let reservations = registry.reservations(&dep.id);
    if reservations.is_empty() {
        return Vec::new();
    }
    let ns = &registry.config.namespace;
    let mut groups = Vec::new();
    if let Some(proj) = project
        && let Some(own) = reservations.get(proj)
        && let Some(res) = own.reserve
    {
        groups.push(scope_buckets(
            ns,
            &format!("r:{proj}:{}", dep.id),
            &format!("project {proj} reserve on {}", dep.id),
            &dep.limits,
            res,
            headroom,
            cost,
            dep.window,
        ));
    }
    let total_reserved: f64 = reservations.values().filter_map(|q| q.reserve).sum();
    let pool = 1.0 - total_reserved;
    if pool > 1e-9 {
        groups.push(scope_buckets(
            ns,
            &format!("pool:{}", dep.id),
            &format!("shared pool on {}", dep.id),
            &dep.limits,
            pool,
            headroom,
            cost,
            dep.window,
        ));
    }
    for (name, quota) in &reservations {
        if project != Some(name.as_str())
            && quota.lend_idle.unwrap_or(false)
            && let Some(res) = quota.reserve
        {
            groups.push(scope_buckets(
                ns,
                &format!("r:{name}:{}", dep.id),
                &format!("project {name} reserve (lent) on {}", dep.id),
                &dep.limits,
                res,
                headroom,
                cost,
                dep.window,
            ));
        }
    }
    groups
}

#[allow(clippy::type_complexity)]
fn plan_task_quotas(
    registry: &Registry,
    project_name: Option<&str>,
    cost: Cost,
    task_id: Option<&str>,
) -> Result<
    (
        Vec<(BucketSpec, LimitUnit)>,
        Vec<Vec<(BucketSpec, LimitUnit)>>,
        Vec<(String, u64)>,
        Vec<Vec<(String, u64)>>,
    ),
    LimiterError,
> {
    let Some(proj_name) = project_name else {
        if let Some(tid) = task_id {
            return Err(LimiterError::InvalidTask(format!(
                "unknown task {tid:?} for unconfigured project"
            )));
        }
        return Ok((Vec::new(), Vec::new(), Vec::new(), Vec::new()));
    };
    let Some(project) = registry.config.projects.get(proj_name) else {
        if let Some(tid) = task_id {
            return Err(LimiterError::InvalidTask(format!(
                "unknown task {tid:?} for project {proj_name:?}"
            )));
        }
        return Ok((Vec::new(), Vec::new(), Vec::new(), Vec::new()));
    };
    let task = if let Some(tid) = task_id {
        let Some(policy) = project.tasks.get(tid) else {
            return Err(LimiterError::InvalidTask(format!(
                "unknown task {tid:?} for project {proj_name:?}"
            )));
        };
        if !policy.enabled {
            return Err(LimiterError::InvalidTask(format!("task {tid:?} is paused")));
        }
        Some((tid, policy))
    } else {
        None
    };

    let ns = &registry.config.namespace;
    let headroom = registry.config.defaults.headroom;
    let window = registry.config.defaults.window;
    let scope = format!("project:{}", percent_encode_strict(proj_name));

    let mut required = scope_buckets(
        ns,
        &scope,
        &format!("project {proj_name}"),
        &project.limits,
        1.0,
        headroom,
        cost,
        window,
    );
    let mut checks = Vec::new();
    if let Some(max_c) = project.limits.max_concurrent
        && max_c > 0
    {
        checks.push((namespace_key(ns, &["conc", &scope]), max_c));
    }
    if let Some((tid, policy)) = task {
        required.extend(scope_buckets(
            ns,
            &format!("{scope}:task:{tid}"),
            &format!("task {tid}"),
            &policy.limits,
            1.0,
            headroom,
            cost,
            window,
        ));
        if let Some(max_c) = policy.limits.max_concurrent
            && max_c > 0
        {
            checks.push((namespace_key(ns, &["conc", &scope, "task", tid]), max_c));
        }
    }

    let mut pools = Vec::new();
    let mut conc_pools = Vec::new();
    let mut all_kinds: Vec<&str> = LIMIT_KINDS.iter().map(|(k, _, _)| *k).collect();
    all_kinds.push("max_concurrent");

    for kind in all_kinds {
        let owners: Vec<(&String, &crate::config::TaskPolicy)> = project
            .tasks
            .iter()
            .filter(|(_, p)| p.enabled && p.reserve.get(kind).unwrap_or(0) > 0)
            .collect();
        if owners.is_empty() {
            continue;
        }
        let total = project.limits.get(kind).unwrap_or(0);
        let mut options: Vec<(String, u64)> = Vec::new();
        if let Some(tid) = task_id
            && let Some((_, own_p)) = owners.iter().find(|(n, _)| n.as_str() == tid)
        {
            options.push((format!("reserve:{tid}"), own_p.reserve.get(kind).unwrap_or(0)));
        }
        let sum_reserved: u64 = owners
            .iter()
            .map(|(_, p)| p.reserve.get(kind).unwrap_or(0))
            .sum();
        let unreserved = total.saturating_sub(sum_reserved);
        if unreserved > 0 {
            options.push(("pool".into(), unreserved));
        }
        for (name, p) in &owners {
            if task_id != Some(name.as_str()) && p.lend_idle {
                options.push((format!("reserve:{name}"), p.reserve.get(kind).unwrap_or(0)));
            }
        }
        if kind == "max_concurrent" {
            conc_pools.push(
                options
                    .into_iter()
                    .map(|(src, val)| (namespace_key(ns, &["conc", &scope, &src]), val))
                    .collect(),
            );
        } else {
            let mut pool = Vec::new();
            for (src, val) in options {
                let single = Limits::single_bucket(kind, val);
                pool.extend(scope_buckets(
                    ns,
                    &format!("{scope}:{src}"),
                    &format!("task allocation {src}"),
                    &single,
                    1.0,
                    headroom,
                    cost,
                    window,
                ));
            }
            pools.push(pool);
        }
    }

    Ok((required, pools, checks, conc_pools))
}

fn weighted_order(deployments: &[Deployment]) -> Vec<usize> {
    let mut rng = rand::rng();
    let mut remaining: Vec<(usize, u32)> = deployments
        .iter()
        .enumerate()
        .map(|(i, d)| (i, d.weight.max(1)))
        .collect();
    let mut order = Vec::with_capacity(remaining.len());
    while !remaining.is_empty() {
        let total: u64 = remaining.iter().map(|(_, w)| u64::from(*w)).sum();
        let mut pick = rng.random_range(0..total);
        let mut chosen = 0;
        for (idx, (_, w)) in remaining.iter().enumerate() {
            if pick < u64::from(*w) {
                chosen = idx;
                break;
            }
            pick -= u64::from(*w);
        }
        order.push(remaining.remove(chosen).0);
    }
    order
}

fn collect_all_concurrency_keys(planned: &[CandidateSpec]) -> Vec<String> {
    let mut keys = Vec::new();
    for cand in planned {
        if let Some((k, _)) = &cand.concurrency {
            keys.push(k.clone());
        }
        for (k, _) in &cand.concurrency_checks {
            keys.push(k.clone());
        }
        for pool in &cand.concurrency_pools {
            for (k, _) in pool {
                keys.push(k.clone());
            }
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Encode `acquire.lua` KEYS and JSON ARGV[1] matching `RedisBackend.acquire()`.
#[allow(clippy::too_many_arguments)]
pub fn encode_acquire_payload(
    candidates: &[CandidateSpec],
    mode: &str,
    rr_key: Option<&str>,
    member: &str,
    lease_ms: u64,
    version_key: Option<&str>,
    version: Option<i64>,
    done_key: Option<&str>,
) -> (Vec<String>, String) {
    let mut keys = KeyTable::new();
    let mut payload_cands = Vec::with_capacity(candidates.len());

    let encode_bucket = |kt: &mut KeyTable, b: &BucketSpec| {
        json!([
            kt.intern(&b.key),
            b.per_unit_ms,
            b.units,
            b.window_ms,
            kt.intern(format!("{}:rate", b.key))
        ])
    };

    for cand in candidates {
        let mut entry = serde_json::Map::new();
        entry.insert("cool".into(), json!(keys.intern(&cand.cooldown_key)));
        let b_list: Vec<Value> = cand
            .buckets
            .iter()
            .map(|(b, _)| encode_bucket(&mut keys, b))
            .collect();
        entry.insert("b".into(), Value::Array(b_list));

        if cand.sources_required {
            entry.insert("sr".into(), json!(1));
        }
        if !cand.sources.is_empty() {
            let s_list: Vec<Value> = cand
                .sources
                .iter()
                .map(|g| {
                    Value::Array(g.iter().map(|(b, _)| encode_bucket(&mut keys, b)).collect())
                })
                .collect();
            entry.insert("s".into(), Value::Array(s_list));
        }
        if let Some((ck, limit)) = &cand.concurrency {
            entry.insert("conc".into(), json!([keys.intern(ck), *limit]));
        }
        let qp: Vec<Value> = cand
            .quota_pools
            .iter()
            .map(|p| Value::Array(p.iter().map(|(b, _)| encode_bucket(&mut keys, b)).collect()))
            .collect();
        entry.insert("qp".into(), Value::Array(qp));
        let cc: Vec<Value> = cand
            .concurrency_checks
            .iter()
            .map(|(k, limit)| json!([keys.intern(k), *limit]))
            .collect();
        entry.insert("cc".into(), Value::Array(cc));
        let cp: Vec<Value> = cand
            .concurrency_pools
            .iter()
            .map(|p| {
                Value::Array(
                    p.iter()
                        .map(|(k, limit)| json!([keys.intern(k), *limit]))
                        .collect(),
                )
            })
            .collect();
        entry.insert("cp".into(), Value::Array(cp));
        payload_cands.push(Value::Object(entry));
    }

    let rr_idx = rr_key.map(|k| keys.intern(k)).unwrap_or(0);
    let vk_idx = version_key.map(|k| keys.intern(k)).unwrap_or(0);
    let done_idx = done_key.map(|k| keys.intern(k)).unwrap_or(0);
    let payload = json!({
        "c": payload_cands,
        "mode": mode,
        "rr": rr_idx,
        "m": member,
        "l": lease_ms,
        "vk": vk_idx,
        "v": version.unwrap_or(0),
        "done": done_idx,
    });
    (keys.into_keys(), payload.to_string())
}

fn decode_acquire_result(raw_json: &str, candidates: &[CandidateSpec]) -> Result<AcquireResult, LimiterError> {
    let raw: Value = serde_json::from_str(raw_json)
        .map_err(|err| LimiterError::Redis(format!("invalid acquire.lua JSON: {err}")))?;
    if raw.get("stale").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(AcquireResult {
            index: None,
            source: None,
            wait_ms: None,
            reasons: Vec::new(),
            pool_sources: Vec::new(),
            concurrency_sources: Vec::new(),
            stale: true,
        });
    }
    let ok_idx = raw.get("ok").and_then(Value::as_u64).unwrap_or(0) as usize;
    if ok_idx > 0 {
        let src = raw.get("src").and_then(Value::as_u64).unwrap_or(0) as usize;
        let pool_sources = raw
            .get("qp")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().map(|n| (n as usize).saturating_sub(1)))
                    .collect()
            })
            .unwrap_or_default();
        let concurrency_sources = raw
            .get("cp")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_u64().map(|n| (n as usize).saturating_sub(1)))
                    .collect()
            })
            .unwrap_or_default();
        return Ok(AcquireResult {
            index: Some(ok_idx - 1),
            source: src.checked_sub(1),
            wait_ms: None,
            reasons: Vec::new(),
            pool_sources,
            concurrency_sources,
            stale: false,
        });
    }

    let wait = raw.get("wait").and_then(Value::as_f64).unwrap_or(-1.0);
    let mut reasons = Vec::new();
    if let Some(arr) = raw.get("why").and_then(Value::as_array) {
        for (r, cand) in arr.iter().zip(candidates.iter()) {
            if let Some(s) = r.as_str() {
                reasons.push(format_reason(s, cand));
            }
        }
    }
    Ok(AcquireResult {
        index: None,
        source: None,
        wait_ms: (wait >= 0.0).then_some(wait),
        reasons,
        pool_sources: Vec::new(),
        concurrency_sources: Vec::new(),
        stale: false,
    })
}

fn format_reason(raw: &str, cand: &CandidateSpec) -> String {
    let Some((kind, idx_str)) = raw.split_once(':') else {
        return raw.to_string();
    };
    if kind == "reserved" {
        return format!("reserved: all of {} is reserved for other projects", cand.deployment_id);
    }
    if kind == "no_source"
        && let Some((g_str, b_str)) = idx_str.split_once(':')
        && let (Ok(g), Ok(b)) = (g_str.parse::<usize>(), b_str.parse::<usize>())
        && let Some(group) = cand.sources.get(g.saturating_sub(1))
        && let Some((bucket, _)) = group.get(b.saturating_sub(1))
    {
        return format!("full: {} (and every other quota source)", bucket.label);
    }
    if let Ok(idx) = idx_str.parse::<usize>()
        && let Some((bucket, _)) = cand.buckets.get(idx.saturating_sub(1))
    {
        return format!("{kind}: {}", bucket.label);
    }
    raw.to_string()
}

/// Encode `settle.lua` KEYS and JSON ARGV[1] matching `RedisBackend.settle()`.
pub fn encode_settle_payload(
    adjustments: &[Adjustment],
    concurrency: Option<(&str, &str)>,
    concurrency_keys: &[String],
    member: &str,
    usage: Option<&UsageWrite>,
    settlement_key: Option<&str>,
) -> (Vec<String>, String) {
    let mut keys = KeyTable::new();
    let mut payload = serde_json::Map::new();

    let adj_list: Vec<Value> = adjustments
        .iter()
        .filter(|a| a.delta_units != 0.0)
        .map(|a| {
            json!([
                keys.intern(&a.key),
                a.per_unit_ms,
                a.delta_units,
                keys.intern(format!("{}:rate", a.key))
            ])
        })
        .collect();
    if !adj_list.is_empty() {
        payload.insert("a".into(), Value::Array(adj_list));
    }

    let cs: Vec<Value> = concurrency_keys
        .iter()
        .map(|k| json!([keys.intern(k), member]))
        .collect();
    payload.insert("cs".into(), Value::Array(cs));
    payload.insert(
        "done".into(),
        json!(settlement_key.map(|k| keys.intern(k)).unwrap_or(0)),
    );

    if let Some((ck, m)) = concurrency {
        payload.insert("cc".into(), json!([keys.intern(ck), m]));
    }

    if let Some(u) = usage {
        let rollup_k: Vec<usize> = u.rollup_keys.iter().map(|(k, _)| keys.intern(k)).collect();
        let rollup_ttl: Vec<u64> = u.rollup_keys.iter().map(|(_, ttl)| *ttl).collect();
        payload.insert(
            "u".into(),
            json!({
                "k": rollup_k,
                "ttl": rollup_ttl,
                "f": u.fields,
            }),
        );
        if let Some((ix_k, ix_m)) = &u.index {
            payload.insert("ix".into(), json!([keys.intern(ix_k), ix_m]));
        }
        let ixs: Vec<Value> = u
            .extra_indexes
            .iter()
            .map(|(k, v)| json!([keys.intern(k), v]))
            .collect();
        payload.insert("ixs".into(), Value::Array(ixs));
        if let Some((s_key, maxlen, entries)) = &u.stream {
            let mut flat = Vec::with_capacity(entries.len() * 2);
            for (k, v) in entries {
                flat.push(k.clone());
                flat.push(v.clone());
            }
            payload.insert("x".into(), json!([keys.intern(s_key), *maxlen, flat]));
        }
    }

    (keys.into_keys(), Value::Object(payload).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_config;
    use std::collections::BTreeMap;

    #[test]
    fn encode_acquire_payload_matches_python_key_schema() {
        let yaml = r#"
namespace: tj
accounts:
  oa:
    provider: openai
    api_key_env: OPENAI_API_KEY
models:
  fast:
    family: gpt
    deployments:
      - account: oa
        model_id: gpt-5-mini
        limits:
          rpm: 100
          max_concurrent: 5
"#;
        let cfg = parse_config(yaml).unwrap();
        let env = BTreeMap::from([("OPENAI_API_KEY".into(), "sk-test".into())]);
        let reg = Registry::new(cfg, &env);
        let dep = &reg.models["fast"].deployments[0];
        let cand = RedisLimiter::plan_candidate(
            &reg,
            None,
            dep,
            Cost {
                input_tokens: 100,
                output_tokens: 50,
            },
            None,
        )
        .unwrap();

        let (keys, json_str) = encode_acquire_payload(
            &[cand],
            "first",
            None,
            "req123",
            180_000,
            Some("{tj}:config"),
            Some(3),
            Some("{tj}:settled:req123"),
        );
        assert!(keys.contains(&"{tj}:cool:fast@oa".to_string()));
        assert!(keys.contains(&"{tj}:b:d:fast@oa:rpm".to_string()));
        assert!(keys.contains(&"{tj}:b:d:fast@oa:rpm:rate".to_string()));
        assert!(keys.contains(&"{tj}:conc:fast@oa".to_string()));
        assert!(keys.contains(&"{tj}:config".to_string()));
        assert!(keys.contains(&"{tj}:settled:req123".to_string()));

        let parsed: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["m"], "req123");
        assert_eq!(parsed["l"], 180_000);
        assert_eq!(parsed["v"], 3);
    }
}
