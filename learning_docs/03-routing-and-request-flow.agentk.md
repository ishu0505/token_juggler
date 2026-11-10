---
title: "Route a request, wait, and fail over"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/client.py", "src/tokenjuggler/estimate.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/router.py", "src/tokenjuggler/types.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Route a request, wait, and fail over

## Simple summary

The unified client accepts text or typed content parts. The router finds a capable route and reserves quota before the provider call.
It settles each attempt and returns one common response shape. Waiting for capacity and recovering from a provider failure are different paths.

## A concrete example

This invented call assumes `demo` has two deployments and a configured fallback model:

```python
result = await tj.generate(
    "demo", "Name one planet.", system="Use one word.",
    max_output_tokens=32, max_wait_seconds=2,
)
print(result.text, result.attempts, result.timings)
```

For a typed result, pass a Pydantic model class through `response_schema=`.
For attachments, pass `[Text("Read this"), File.from_path("sample.pdf")]` using an invented local file you supply.
`thinking` accepts `minimal`, `low`, `medium`, or `high`. `temperature` is sent only when explicitly set.

## The exact path

1. **Normalize and identify the call.** `generate()` creates parts, resolves task/job context, refreshes central config, and creates a runtime call. Code: [src/tokenjuggler/client.py:203](../src/tokenjuggler/client.py#L203).
2. **Build the route chain.** `Router.generate()` considers the primary and its listed fallback models, then filters by required capabilities. Code: [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94).
3. **Estimate the reservation.** `estimate_input_tokens()` counts text and files. `reservation_cost()` reserves full output in strict mode or a bounded guess in estimate mode. Code: [src/tokenjuggler/estimate.py:135](../src/tokenjuggler/estimate.py#L135).
4. **Reserve a route.** `Limiter.acquire()` selects and admits one route atomically in the backend. A full route returns a wait estimate. Code: [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263).
5. **Send and settle one attempt.** `Router._attempt()` invokes the adapter and records actual usage, or settles a classified failure. Code: [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182).
6. **Return or try again.** A successful response includes attempts and timings. If no route can proceed, the router waits within its remaining budget or raises. Code: [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94).

## Diagram

```mermaid
flowchart TD
    n0["Normalize and identify the call"]
    n1["Build the route chain"]
    n0 --> n1
    n2["Estimate the reservation"]
    n1 --> n2
    n3["Reserve a route"]
    n2 --> n3
    n4["Send and settle one attempt"]
    n3 --> n4
    n5["Return or try again"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Strategy choices

`priority` tries routes in configured order. `round_robin` rotates the starting route with a shared counter.
`weighted` produces a random priority order; higher weights tend to come earlier. Zero-weight routes remain last resorts.
`least_used` selects the candidate with the lowest computed bucket score. It is not a provider-latency predictor.

### Reservations and token estimates

Text and schema characters contribute to input estimates. PDFs use detected page objects or a size fallback.
Images use a per-family estimate. WAV headers can supply duration; other audio uses byte size. Video uses byte size.
`File.from_path()` reads bytes into memory. Redis receives accounting data, not file bytes or prompts.
Strict mode reserves the output cap. Estimate mode reserves `min(cap, max(output_floor, ceil(input * output_ratio)))`.
Actual input/output counts replace the estimate at settlement when a successful non-streaming response provides them.

### Failure policy

A 429 starts a route cooldown, using a numeric Retry-After when available. Auth/access/unknown-model errors get a longer cooldown.
Transient failures can move to another route. Same-route retries are off by default; enabling them limits total attempts per route with `max_attempts`.
A bad request is raised immediately. Another credential cannot repair the same malformed request.
When no candidate has room, the router checks later models in the chain before sleeping.
The fallback list is the primary model's explicit list; `_chain()` does not recursively walk every fallback's own fallback list.

### Response and parsed output

`Response` contains text, served model, deployment, provider, usage, price-derived cost, latency, truncation, attempts, timings, parsed data, and raw provider response.
Timings distinguish provider, failed attempts, queue wait, limiter, settlement, total, and calculated overhead.
For a Pydantic schema class, valid complete JSON becomes `parsed`. A raw schema dictionary does not create a typed object.
Truncated or invalid JSON can leave `parsed=None` without hiding the text.

### Synchronous callers and typed results

`generate_sync(model, parts, **kwargs)` accepts the same generation options. It submits the coroutine to a shared background event loop and blocks for its result.
Use the async API inside an async application so the calling event loop stays free. Keep client shutdown part of the application's lifecycle.
The synchronous bridge is defined in [src/tokenjuggler/client.py:332](../src/tokenjuggler/client.py#L332).

This invented fragment uses the already configured `tj` client and asks for a typed result:

```python
from pydantic import BaseModel

class Planet(BaseModel):
    name: str

result = await tj.generate("demo", "Name one planet.", response_schema=Planet,
                           max_output_tokens=64)
if result.parsed is not None:
    print(result.parsed.name)
```

`File.from_bytes(data, filename, mime_type=...)` accepts application-owned bytes instead of reading a file path.
`system`, `response_schema`, `max_output_tokens`, `thinking`, `temperature`, `job_id`, `task_id`, and `max_wait_seconds` are the public per-call options.


## What comes out

An illustrative response serves `demo@secondary` after `demo@primary` returns a rate limit.
`attempts` explains both tries. One user request can therefore create several request-limit charges and attempt records.

## Failure and edge cases

`NoCapableDeployment` means no route can carry the input. `AllRoutesFailed` means the usable attempts failed.
`QuotaExceeded` means admission cannot fit the request, or the wait budget ended.
The wait budget limits admission waits; it is not a strict wall-clock cap for all provider work and retries.
Cancellation after sending keeps conservative estimated usage while releasing concurrency. It does not prove that the provider stopped generating.

## Next

- [How Redis stores and protects shared quota](04-redis-and-quota-storage.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** Why does routing reserve before calling a provider?
2. **Easy.** What does a unified call return?
3. **Medium.** What can happen when the primary route is full?
4. **Medium.** Why does a bad request stop failover?
5. **Hard.** Why can a cancelled call retain token charges?
6. **Hard.** Why is max_wait_seconds not an end-to-end deadline?

<details>
<summary>Check your answers</summary>

1. **Easy.** To check quota before the call can consume it. Admission prevents competing callers from spending the same room. Final usage arrives later. [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263)

2. **Easy.** A response with content, usage, and routing details. Response carries text, deployment, attempts, usage, and timings. [src/tokenjuggler/types.py:142](../src/tokenjuggler/types.py#L142)

3. **Medium.** Another eligible route or fallback can serve it. The router explores its chain before waiting or rejecting. [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94)

4. **Medium.** The same invalid input is unlikely to improve elsewhere. BadRequest is raised rather than treated as a route-specific outage. [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182)

5. **Hard.** Upstream work may continue after local cancellation. Unknown usage requires conservative settlement; local cancellation is not proof of zero provider work. [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182)

6. **Hard.** It governs quota waiting, while provider work has its own timeout. Router attempts and provider latency are separate from admission wait. [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94)

</details>
