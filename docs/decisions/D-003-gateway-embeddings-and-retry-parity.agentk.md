---
id: D-003
status: accepted
date: 2026-12-18
supersedes: none
source_paths: [gateway/src/proxy.rs, gateway/src/estimate.rs, gateway/src/config.rs, src/tokenjuggler/settings.py, src/tokenjuggler/registry.py]
---

# D-003: Serve OpenAI-compatible embeddings in the Rust gateway only, and honor the retry policy there

## Decision

Add the `openai_embeddings` wire API (`POST /v1/embeddings`) to the Rust gateway for Docu Nom Nom narrative-block indexing (G-011 Stage 3A, `T-015`). Embeddings reserve estimated input tokens and no output tokens, and settle to the provider's `usage.prompt_tokens`. The Python config schema accepts the value so one central config still loads in both runtimes, but the Python registry lists such deployments as unavailable.

The gateway now applies `defaults.retry` to **embeddings only**: an embeddings deployment may be tried `max_attempts` times per request when retry is enabled, else once. A same-deployment retry never starts after `max_wait_seconds`. Failover to an untried deployment is always allowed, as on main (it works with `max_wait_seconds: 0`); a request is bounded by the number of deployments times `request_timeout_seconds`. Transient failures (including a broken response body) back off with the Python `Router._backoff` formula; 429s wait for the deployment's cooldown through the limiter. Generation routes (Anthropic Messages, Responses, GenAI) keep the pre-G-011 behavior of one attempt per deployment, then failover, because a timed-out or half-read call may already have been processed and billed upstream. The config schema is unchanged, so Python still parses the same `defaults.retry` block. The Python router uses the same rule (`_attempts_allowed`): with retry on, it retries the same deployment only for embeddings, which it does not route today, so in practice the Python library now always fails over instead of retrying. This replaces the old opt-in same-route retry for generation; the Python registry logs a warning when `retry.enabled` is set and the config has no embeddings deployment.

A provider 429 keeps the request counted but refunds its input-token estimate, in both the gateway and the Python router, so 429 storms do not drain our own `input_tpm`. Each usage count is read as a number; a missing, `null`, non-numeric or overflowing count settles on the reservation for that field with `usage_estimated=True`, never on zero tokens, and the response then carries `x-tokenjuggler-usage-estimated: true`. A non-numeric Anthropic cache field also marks the usage estimated, and a missing Anthropic input count falls back to at least the reported cache tokens. The Python adapters and native transport follow the same rule (`AdapterResult.unreported`, `settled_usage`). Upstream `x-tokenjuggler-*` response headers are dropped; only the gateway sets them.

## Why

- Docu Nom Nom already calls the gateway with a caller key and job ID (G-001). Embeddings reuse that path, its Redis quotas, failover and the `{ns}:calls` stream.
- Before this change the gateway tried each deployment once per request and ignored `defaults.retry`. In the burst test, with retry off, 2 of 256 requests per run returned 429 to the caller when both deployments returned 429. With retry on, 0 of 256 did in 3 runs.
- A Python embeddings adapter has no caller yet. Adding one later does not change the config value.

## Alternatives considered

- **Python embeddings adapter as well:** deferred; no in-process caller needs it.
- **`retry.apis` config list:** rejected; it would need a matching Python schema change. Scoping by wire API keeps both parsers unchanged.
- **Gateway-only per-job Redis rollup:** rejected for now. It would add a Redis key that Python does not write. Per-job cost is in the `{ns}:calls` stream entries (`job_id`, `cost_usd`) and in the `x-tokenjuggler-*` response headers.

## Evidence

- [`experiments/results/embed_burst_20261218.json`](../../experiments/results/embed_burst_20261218.json), summary in [`experiments/EXPERIMENTS.agentk.md`](../../experiments/EXPERIMENTS.agentk.md#2026-12-18-embedding-burst-g-011-stage-3a).

## What would reverse it

A Python caller that needs embeddings in-process, or a provider whose embeddings API is not OpenAI-compatible.
