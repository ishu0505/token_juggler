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

The gateway now applies `defaults.retry` the same way as Python `Router.generate`: a deployment may be tried `max_attempts` times per request when retry is enabled, else once. Transient failures back off with the Python formula; 429s wait for the deployment's cooldown through the limiter.

## Why

- Docu Nom Nom already calls the gateway with a caller key and job ID (G-001). Embeddings reuse that path, its Redis quotas, failover and the `{ns}:calls` stream.
- Before this change the gateway tried each deployment once per request and ignored `defaults.retry`. In the burst test, with retry off, 2 of 256 requests per run returned 429 to the caller when both deployments returned 429. With retry on, 0 of 256 did in 3 runs.
- A Python embeddings adapter has no caller yet. Adding one later does not change the config value.

## Alternatives considered

- **Python embeddings adapter as well:** deferred; no in-process caller needs it.
- **Gateway-only per-job Redis rollup:** rejected for now. It would add a Redis key that Python does not write. Per-job cost is in the `{ns}:calls` stream entries (`job_id`, `cost_usd`) and in the `x-tokenjuggler-*` response headers.

## Evidence

- [`experiments/results/embed_burst_20261218.json`](../../experiments/results/embed_burst_20261218.json), summary in [`experiments/EXPERIMENTS.agentk.md`](../../experiments/EXPERIMENTS.agentk.md#2026-12-18-embedding-burst-g-011-stage-3a).

## What would reverse it

A Python caller that needs embeddings in-process, or a provider whose embeddings API is not OpenAI-compatible.
