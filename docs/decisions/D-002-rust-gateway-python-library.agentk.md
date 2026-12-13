---
id: D-002
status: accepted
date: 2026-11-30
supersedes: none
source_paths: [src/tokenjuggler/limiter/lua/, src/tokenjuggler/limiter/backend.py, src/tokenjuggler/native/transport.py]
---

# D-002: Build the standalone HTTP gateway in Rust and keep the in-process library in pure Python

## Decision

Build the standalone HTTP inference gateway (`T-003`) in Rust (`Axum` + `tokio` + `reqwest` + `redis`), while keeping the in-process `tokenjuggler` library in pure Python (no full Python rewrite and no PyO3 extension). Both runtimes share the exact same Redis key schema and production Lua scripts in `src/tokenjuggler/limiter/lua/`.

## Why

Aligns with the repo's priorities (**quota correctness**, **compatibility**, then **speed**) and the requirement to support both deployment shapes:

- **Standalone gateway speed and density:** Under a 1 vCPU / 512 MiB container cap, real Python `TokenJuggler` saturated at ~450–500 RPS and collapsed at 1,000–2,000 RPS, whereas Rust running the exact same production Lua scripts completed 100% through 2,000 RPS with >35× less CPU per completed stream and ~3.3× less peak RAM.
- **In-process Python compatibility:** Keeping the Python library pure Python preserves frictionless `pip install tokenjuggler` and native SDK compatibility (`openai`, `anthropic`, `google-genai`) with only `0.35–1.47 ms` per-call overhead (negligible vs. `200–2,000+ ms` LLM latency).
- **Shared quota correctness:** Sharing `src/tokenjuggler/limiter/lua/*.lua` lets Python in-process workers and Rust gateway replicas enforce the same Redis quota pools simultaneously without diverging accounting rules.

## Alternatives considered

- **Pure Python HTTP gateway (`uvicorn` + `TokenJuggler`):** Rejected for the standalone gateway because isolated benchmarks showed it saturates 1 vCPU at ~450–500 RPS (`120–131 s` CPU vs `7.1–7.7 s` in Rust) and degrades to multi-second tail latency under 400 concurrent streams.
- **Go HTTP gateway (`net/http`):** Considered in the 2026-11-28 pilot; achieved similar peak RAM (`77 MiB`) to Rust (`86 MiB`) but used ~2.2× more CPU (`17.6 s` vs `7.8 s`), so Rust won on container efficiency.
- **Full Rust rewrite + PyO3 Python bindings:** Rejected for now because in-process Python overhead is already `0.35–1.47 ms/call`; adding PyO3 wheel builds across platforms adds packaging complexity without solving a real in-process bottleneck.

## Evidence

- Isolated real-TokenJuggler Python vs. feature-parity Rust benchmark: [`experiments/results/python_vs_rust_isolated_20261130.json`](../../experiments/results/python_vs_rust_isolated_20261130.json) and summary in [`experiments/EXPERIMENTS.agentk.md`](../../experiments/EXPERIMENTS.agentk.md#2026-11-30-isolated-real-tokenjuggler-python-vs-rust).
  - `steady_500`: Python TTFC p99 `37.8–2,543 ms` vs Rust `14.7–14.8 ms`.
  - `push_1000` / `push_2000`: Python collapsed (`38–53%` and `13–18%` completion) vs Rust `100%` completion (`14.1–17.0 ms` TTFC p99, `0.20 ms` median pre-upstream latency).
  - `concurrency_400`: Python `27.8–37.7 s` (`962–1,520/1,600` complete) vs Rust `1.13–1.32 s` (`1,600/1,600` complete).
  - Resource usage: Python `120.1–130.6 s` CPU / `144.8–146.3 MiB` peak RAM vs Rust `7.08–7.73 s` CPU / `41.4–47.8 MiB` peak RAM.
  - In-process Python breakdown: `0.347 ms` (`InProcessBackend`) / `1.465 ms` (`RedisBackend`).
- Prior 3-way pilot: [`experiments/results/gateway_parallel_20261128.json`](../../experiments/results/gateway_parallel_20261128.json).

## What would reverse it

- If maintaining two config/routing implementations (Python + Rust) causes recurring quota or wire-API drift despite shared Lua scripts and cross-language parity tests, consider either compiling a shared Rust core via PyO3 or moving to a gateway-only model.
- If in-process Python workers ever exceed ~500 calls/sec per process and profiling shows Python CPU (not Redis or provider I/O) is the bottleneck, revisit a targeted PyO3 extension.


## Local Docu Nom Nom pilot

The G-001 overlay builds the Rust gateway from a local checkout and runs it
alongside the worker and Redis. The caller key can restrict provider routes
through a named profile in the gateway YAML. The smoke test verified 429
failover, lease release, and token accounting for completed Claude streams
with a simulated upstream.
