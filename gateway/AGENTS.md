# tokenjuggler-gateway (Rust)

Standalone authenticated HTTP inference gateway sharing the exact Redis key
schema and Lua scripts (`../src/tokenjuggler/limiter/lua/*.lua`) with the
pure-Python `tokenjuggler` library (`D-002`).

## Map

| Path | What |
|---|---|
| `Cargo.toml` | Crate manifest (`axum`, `tokio`, `reqwest`, `redis`, `serde`) |
| `Dockerfile` | Multi-stage slim container build (run from repo root) |
| `src/main.rs` | CLI/env entrypoint, static or central Redis config, graceful shutdown |
| `src/lib.rs` | Crate root re-exporting gateway modules |
| `src/lua.rs` | `include_str!` Lua scripts, `KeyTable`, hash-tag keys, strict percent-encoding |
| `src/config.rs` | Validated TokenJuggler YAML schema matching `tokenjuggler.settings` |
| `src/registry.rs` | Env credential resolution and routable deployments |
| `src/central.rs` | Central `{ns}:config` Redis reader and atomic snapshot reload |
| `src/limiter.rs` | Atomic Redis Lua `acquire`/`settle`/`renew`/`cooldown` + timeout rollback |
| `src/estimate.rs` | Pre-call token estimators (incl. embeddings `input`), output cap injection, usage parsers |
| `src/tracking.rs` | Cost calculation and `UsageWrite` rollup/stream payloads |
| `src/auth.rs` | Caller API key auth mapping to `(project, environment, profile, task_id, job_id)` |
| `src/proxy.rs` | Axum wire-API proxy (incl. OpenAI-compatible embeddings), failover, embeddings-only retry, `x-tokenjuggler-*` telemetry headers, RAII SSE settlement |
| `src/anthropic_sse.rs` | Anthropic stream usage for quota settlement |
| `tests/redis_parity.rs` | Lua key-schema parity; live-Redis failover test (`--ignored`) |
| `tests/embeddings_burst.rs` | G-011 embedding burst: pacing, 429 failover, per-job cost (`--ignored`, needs Redis) |
| `tests/proxy_regressions.rs` | PR #5 review regressions: missing usage, forged headers, retry deadline, max_wait 0 failover, 429 refund, body-cut backoff (`--ignored`) |

## Run & Check

From `gateway/`:
```bash
cargo test
cargo clippy --all-targets
```

## Rules

- Never fork `src/tokenjuggler/limiter/lua/*.lua`; always embed them via `include_str!`.
- Keep provider API keys strictly server-side; strip caller auth headers before proxying.
- Settle every concurrency hold exactly once (including SSE disconnects and Redis acquire timeouts).
