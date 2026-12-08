# Experiment ledger

One row per experiment folder beside this file, updated by the `lineage`
skill when a run finishes. Every row has an outcome; one not run yet says
`pending: not run yet`. "Decision" is an id in `DECISIONS.agentk.md`.

| Folder | Question | Scale | Outcome | Report | Decision |
|---|---|---|---|---|---|
| `results/` | exp1_gemini38_primary | Saved historical run | 8/14 calls succeeded | `results/exp1_gemini38_primary_20260925_235847.json` | none |
| `results/` | exp2_gpt56terra_primary | Saved historical run | 8/12 calls succeeded | `results/exp2_gpt56terra_primary_20260925_235908.json` | none |
| `results/` | exp3_latency_20260926_004213 | Saved historical run | Recorded latency measurements; see report | `results/exp3_latency_20260926_004213.json` | none |
| `experiments/` | How does the Python native transport behave under concurrent simulated streams? | Up to 1,000 open streams per wave | In-process peak RSS 81–83 MiB and first-chunk p99 150–176 ms across three runs at 1,000 streams | [2026-11-28 simulated streams](#2026-11-28-simulated-streams) | none |
| `results/` | How do Python, Go, and Rust gateway prototypes behave when run together? | 32,835 requests per lane, up to 2,000 offered requests/sec per lane | Peak container memory 161 MiB Python, 77 MiB Go, 86 MiB Rust. No unexpected exits or OOM kills | [Summary](#2026-11-28-parallel-gateway-pilot), [measurements](results/gateway_parallel_20261128.json) | D-002 |
| `results/` | How does real Python TokenJuggler compare against feature-parity Rust in isolated runs? | 32,400 sweep reqs/run (200–2,000 RPS + 400 concurrent streams + 10% failover), 2 alternating repeats, plus 3 s Redis pause and 1,000-call in-process breakdown | Python saturated at ~450–500 RPS (120–131 s CPU, 145–146 MiB peak); Rust completed 100% through 2,000 RPS (7.1–7.7 s CPU, 41–48 MiB peak); in-process Python overhead 0.35–1.47 ms/call | [Summary](#2026-11-30-isolated-real-tokenjuggler-python-vs-rust), [measurements](results/python_vs_rust_isolated_20261130.json) | D-002 |

Other live smoke and model-validation reports are stored in `results/`. No new provider calls ran during setup.

## 2026-11-28 simulated streams

Measured the Python native streaming transport at `e4f047f` on arm64 macOS 26.6.2 with Python 3.12.13. The harness called `RoutingCore.route` with one configured deployment and stubbed the upstream send. Each response yielded ten small SSE chunks, one every 100 ms. Each fresh Python process warmed up with ten streams, then ran three synchronized waves at each concurrency level. The single-stream smoke case used 12 waves. All streams completed and the harness checked that both the mock and transport released their open streams after each wave. The repository test suite passed all 191 tests.

- In-process backend at 100, 500 and 1,000 simultaneous streams had peak RSS of 57, 70 and 81 MiB in the first run. First-chunk p99 was 102, 101 and 153 ms. At 1,000 streams, two repeat runs gave 150 and 176 ms p99 and 82 and 83 MiB peak RSS. Across the three runs, p99 time from entry into the request coroutine to the mock upstream call was 0.33–0.35 ms. Process CPU time averaged 0.33–0.34 ms per completed stream.
- In-process fakeredis at 100, 500 and 1,000 streams had first-chunk p99 of 103, 432 and 950 ms, with 58, 74 and 82 MiB peak RSS. Fakeredis executes in the same process as routing and stream timers. These numbers measure that combined process and cannot estimate networked Redis latency.
- First-chunk timing starts when the request coroutine begins and includes the mock's 100 ms first-chunk delay. Peak RSS includes the harness, fixtures, and imports. The workload exercises synchronized bursts and stream cleanup. Production HTTP ingress, real Redis, upstream sockets, and a Go or Rust implementation were outside this run.
- This is a baseline for T-006. A deployment comparison needs real Redis and streaming HTTP, with separate load generation and gateway processes. Measure time to first chunk at the client, gateway CPU and RSS, and successful streams per task under both steady load and bursts.

## 2026-11-28 parallel gateway pilot

Ran three isolated Docker Compose lanes concurrently on arm64 Docker Desktop. Each had a gateway limited to one vCPU and 512 MiB, a separate Redis 7 instance, a separate mock SSE provider, and its own scheduled load generator. Each lane replayed the same seeded sequence of input sizes, output sizes, first-chunk delays, and chunk gaps. No provider calls used external credentials or networks.

The gateways were disposable HTTP prototypes built with Python aiohttp, Go net/http, and Rust Axum. They shared an experiment-specific atomic Redis Lua script with four fixed-window limits and an expiring concurrency hold. They used different HTTP and Redis clients. The run exercises the proposed gateway shape. It does not measure production TokenJuggler routing, provider SDKs, reservation settlement, or failover.

- Across 32,835 offered requests per lane, Python completed 26,091 streams, Go 26,058, and Rust 26,055. Remaining outcomes in each lane were quota denials, 93 injected upstream failures, and 123 intentional client cancellations. Each lane cleared its holds after the load run.
- Peak cgroup memory was 160.9 MiB Python, 77.3 MiB Go, and 85.6 MiB Rust. Gateway CPU time over the same workload, measured after warm-up, was 19.06, 17.56, and 7.83 seconds respectively. No gateway had an unexpected exit or OOM kill.
- At 400 offered requests/sec across four models, all three completed 8,000 out of 8,000 streams. First-chunk p99 was 551, 551, and 550 ms in Python, Go, Rust order. At 2,000 offered requests/sec per lane, p95 was 159, 129, and 128 ms. These include randomized mock delay and run under shared-host contention. They do not establish a production latency ranking.
- An hourly counter seeded at 359,990 admitted the next 10 requests and rejected 15 in each lane. Separate runs hit the input-token, output-token, and per-second request caps. This pilot used a seeded boundary check and short load phases. It did not run an unseeded hour or multi-hour soak.
- A second concurrent run applied a 4.5-second Redis pause, then killed and restarted each disposable gateway while traffic continued. Out of 2,000 requests per lane, 1,915, 1,625, and 1,620 streams completed. Python had 19 Redis 503 responses and 4.30 seconds p99 on successes. Go and Rust returned 351 and 353 Redis 503 responses with roughly 1.07 seconds p99 on successes. Rust retained 366 sorted-set holds immediately after the run compared with 22 in Python and 24 in Go. This is consistent with Redis executing some queued admissions after a caller timed out. A probe after lease expiry verified successful streaming and zero remaining holds in each lane.

The largest measured differences were container memory and CPU. A production choice still needs aligned Redis failure and timeout behavior, equivalent gateway features, and repeated isolated runs. T-006 remains open.

## 2026-11-30 isolated real-TokenJuggler Python vs Rust

Ran isolated, alternating Docker runs (`Python #1 → Rust #1 → Python #2 → Rust #2`) on arm64 Docker Desktop, one gateway container at a time capped at 1 vCPU and 512 MiB, against a dedicated Redis 7 container and a dedicated Go mock SSE upstream (`direct_500` TTFC p99 16.3 ms, `direct_1500` TTFC p99 14.4 ms). Both gateways ran the exact production `src/tokenjuggler/limiter/lua/acquire.lua` and `settle.lua` scripts with aligned 500 ms Redis timeouts, two-deployment priority routing (`primary` + `backup`), and upstream 503 failover. Python ran the real `tokenjuggler` package (`TokenJuggler`, `RoutingCore`, `RedisBackend`, `httpx`) under `uvicorn` + `Starlette`; Rust ran `Axum` + `redis` + `reqwest`.

- **Saturation & throughput (1 vCPU / 512 MiB):** Both completed 100% at 200 RPS (`steady_200`: Python TTFC p99 17.0–18.3 ms, Rust 14.3–14.4 ms) and 10% primary 503 failover (`1,200/1,200` each). At 500 RPS, Python hit its saturation knee (repeat 1 TTFC p99 2,543 ms; repeat 2 37.8 ms), while Rust stayed flat (14.7–14.8 ms). At 1,000 and 2,000 RPS, Python collapsed (`3,057–4,215/8,000` and `2,131–2,884/16,000` completed, 14 s+ p99, thousands of client timeouts), while Rust completed `8,000/8,000` and `16,000/16,000` (100%) with TTFC p99 14.1–17.0 ms and gateway pre-upstream p50 `0.20 ms` / p99 `1.46–1.47 ms`.
- **400 concurrent long streams (1,600 reqs):** Python completed `962–1,520/1,600` in `27.8–37.7 s` (TTFC p50 `4.3–4.5 s`); Rust completed `1,600/1,600` in `1.13–1.32 s` (TTFC p50 `55.2–58.2 ms` vs 50 ms mock delay).
- **CPU & memory:** Across the sweep, Python consumed `120.1–130.6 s` CPU (`255–363` throttled periods) and peaked at `144.8–146.3 MiB` RSS; Rust consumed `7.08–7.73 s` CPU (`0–1` throttled periods) and peaked at `41.4–47.8 MiB` RSS while completing >2× as many streams. Both finished the sweep with `0` leaked concurrency holds.
- **Aligned 500 ms Redis pause (`3 s` pause at 200 RPS):** Python completed `1,594/2,000` (`401` HTTP 503, `5` stream errors, pre-upstream p99 `1,546 ms` across observe + acquire + settle, `0` immediate holds). Rust completed `1,493/2,000` (`507` HTTP 503, `0` stream errors, pre-upstream p99 `503 ms`); cancelling the `redis-rs` future on timeout left `507` queued holds in Redis until lease expiry, a known client-cancellation behavior to handle explicitly in any production Rust gateway.
- **In-process Python breakdown (1,000 calls):** Pure `InProcessBackend` averaged `0.347 ms` wall (`0.175 ms` CPU, p99 `0.483 ms`); `RedisBackend` against local Redis averaged `1.465 ms` wall (`0.571 ms` CPU, p99 `2.019 ms`).

Conclusion: for a **standalone HTTP gateway** (`T-003`), Rust is decisively superior (>4× RPS ceiling, ~3.3× lower peak RAM, >35× lower CPU per completed stream on the same production Lua). For the **in-process Python library**, Python's `0.35–1.47 ms` per-call overhead is negligible compared to LLM API latency, so keeping the in-process package in pure Python while building the optional standalone gateway in Rust (sharing the exact same Redis Lua contract) is the strongest architecture.
