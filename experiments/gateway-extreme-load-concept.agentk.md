# Extreme-load benchmark for the inference gateway

Author: Ishaan  
Date: 2026-11-28  
Status: Working hypothesis for EGM review

## Overview

The previous stream test ran the mock model and the Python transport on the same event loop. That makes it hard to tell whether the reported tail delay came from gateway work or from the simulated upstream timers. Put the load generator, gateway, mock model, and Redis in separate processes. Feed Python, Go, and Rust the same timed requests and compare how they behave under identical CPU and memory limits.

## Workload

Give each simulated model its own limits: 50M input tokens per minute, 15M output tokens per minute, 1,000 requests per second, and 360,000 requests per hour. At steady load the hourly cap allows 100 requests per second per model. Treat production peaks as summary statistics and label the low-load replay as synthetic.

Generate one seeded request schedule for all implementations. Vary input length, output length, time to first chunk, and time between chunks. Include rare long outputs and slow clients. Use realistic HTTP payload sizes and record the scheduled token counts. Compare what the gateway reserves and settles against the mock's token counts using the same accounting rules for each candidate.

- **Steady near the limits.** Run at 100 requests per second per model with average requests of 8,000 input and 2,400 output tokens. This offers 48M input and 14.4M output tokens per minute. Start with one model, then repeat with four independent quota pools.
- **Short bursts and overload.** Send bursts of 1,000 and 2,000 offered requests per second per model. Use small payloads to isolate the request-rate limit. Then repeat with large requests and long streams to put pressure on memory, admission, and backpressure.
- **One limit at a time.** Drive just above each of the four limits while leaving room in the other three. Include a wall-clock hour test with small payloads that crosses 360,000 requests and checks recovery according to the configured window. Keep accelerated quota tests separate from latency results.
- **Failures and soak.** Inject slow clients, disconnects, upstream 429s and 5xx errors, an interrupted Redis connection, and a killed gateway replica. Run sustained traffic for multiple hours to detect growth in memory, connections, tasks, and quota holds.

## Comparison and pass criteria

Use one common streaming HTTP contract and the same Redis Lua admission logic. Require the same behavior for routing, quotas, retries, cancellation, and settlement. Run the load generator and mock with spare capacity and measure their delays independently. Run each candidate multiple times, randomize run order, and publish the seed, config, resource limits, and run duration.

Measure client p50, p95, and p99 time to first chunk from scheduled arrival. Also record gateway pre-upstream time, successful streams per task, process CPU per completed stream, and peak and steady container memory. Count quota denials, unexpected errors, timeouts, and dropped or truncated streams separately so a fast rejection cannot improve the successful-stream score.

Require zero unexpected exits or OOMs during the test, zero quota invariant failures, bounded queues, and recovery after deliberate faults. Check whether quota holds settle or expire correctly after a restart and whether healthy traffic resumes. A candidate wins only if it passes these gates and improves latency or task capacity at the same error and latency targets. Set the absolute latency and memory targets before using the results to choose a language.

## Alternatives and sequence

- Start with Python to validate the harness and establish the full-path baseline. A direct-to-mock run exposes limits in the generator and mock before they distort the language comparison.
- Compare thin Go and Rust gateways with equivalent streaming and quota behavior. A candidate that forwards to a Python adapter would measure another network hop and a second runtime.
- Compare deployment placement separately. Run the language comparison with the same gateway placement for all candidates. Use a follow-up placement test to compare shared Fargate, a sidecar, and Lambda if needed.

This phase designs the experiment. Production traffic, paid model calls, application changes, and starting benchmark runs are outside this phase.
