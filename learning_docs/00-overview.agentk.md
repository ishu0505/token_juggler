---
title: "From a model request to a tracked response"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["pyproject.toml", "src/tokenjuggler/__init__.py", "src/tokenjuggler/adapters/__init__.py", "src/tokenjuggler/adapters/anthropic_messages.py", "src/tokenjuggler/adapters/base.py", "src/tokenjuggler/adapters/genai.py", "src/tokenjuggler/adapters/openai_responses.py", "src/tokenjuggler/central.py", "src/tokenjuggler/cli.py", "src/tokenjuggler/client.py", "src/tokenjuggler/docs/__init__.py", "src/tokenjuggler/estimate.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/limiter/lua/acquire.lua", "src/tokenjuggler/limiter/lua/observe.lua", "src/tokenjuggler/limiter/lua/renew.lua", "src/tokenjuggler/limiter/lua/settle.lua", "src/tokenjuggler/native/__init__.py", "src/tokenjuggler/native/transport.py", "src/tokenjuggler/registry.py", "src/tokenjuggler/router.py", "src/tokenjuggler/runtime.py", "src/tokenjuggler/settings.py", "src/tokenjuggler/templates/__init__.py", "src/tokenjuggler/templates/central.yaml", "src/tokenjuggler/templates/full.yaml", "src/tokenjuggler/templates/minimal.yaml", "src/tokenjuggler/tracking.py", "src/tokenjuggler/types.py", "src/tokenjuggler/ui/__init__.py", "src/tokenjuggler/ui/server.py", "src/tokenjuggler/ui/static/index.html", "src/tokenjuggler/utils/__init__.py", "src/tokenjuggler/utils/logger.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# From a model request to a tracked response

## Simple summary

Tokenjuggler is a Python library for routing model calls and sharing quota safely.
Your application calls provider endpoints directly. Redis optionally shares accounting and central configuration between workers.
The optional admin server manages configuration and reads runtime data. It is separate from the provider request path.

## A concrete example

This invented service asks logical model `demo` to name a planet. It has a primary and secondary provider route.
The primary is at quota, so the router admits the secondary. The response might be `Mars`.
The same quota keys prevent another worker from spending already reserved room.
See chapter 01 for a complete configuration and application entry point.

## The exact path

1. **Load the client and routes.** `from_config()` reads local YAML; `connect()` instead fetches versioned YAML from Redis. Both build a registry and routing objects. Code: [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48).
2. **Resolve request identity and content.** `generate()` creates typed parts, resolves task/job identity, and starts an observation. Code: [src/tokenjuggler/client.py:203](../src/tokenjuggler/client.py#L203).
3. **Choose capable candidates.** `Router.generate()` checks model capabilities, fallback models, and estimated reservation costs. Code: [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94).
4. **Select and reserve one route.** `Limiter.acquire()` asks the backend for one atomic route admission across every quota scope. Code: [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263).
5. **Call the provider.** The chosen adapter translates the request into the provider protocol. Native clients use their separate HTTP routing path. Code: [src/tokenjuggler/adapters/__init__.py:26](../src/tokenjuggler/adapters/__init__.py#L26).
6. **Settle and record the attempt.** The router supplies actual usage to the limiter/tracker, then builds a response. Redis settlement also stores usage. Code: [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182).
7. **Finish runtime and resources.** The client closes the call observation in a finally block. Application shutdown closes owned streams, SDK clients, and backend. Code: [src/tokenjuggler/client.py:298](../src/tokenjuggler/client.py#L298).

## Diagram

```mermaid
flowchart TD
    n0["Load the client and routes"]
    n1["Resolve request identity and content"]
    n0 --> n1
    n2["Choose capable candidates"]
    n1 --> n2
    n3["Select and reserve one route"]
    n2 --> n3
    n4["Call the provider"]
    n3 --> n4
    n5["Settle and record the attempt"]
    n4 --> n5
    n6["Finish runtime and resources"]
    n5 --> n6
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### The main parts and their boundaries

`client.py` exposes the public async API, local/central construction, context, reporting, and cleanup.
`settings.py` validates YAML; `registry.py` resolves credentials, endpoints, capabilities, and deployment overrides.
`types.py` defines shared requests, parts, responses, and token usage. `estimate.py` guesses reservation cost without a network tokenizer.
`router.py` coordinates unified route choice, failures, waits, provider attempts, settlement, and responses.
`limiter/` constructs accounting plans. `backend.py` implements Redis or local memory; Lua scripts perform shared admission, renewal, settlement, and observations.
`adapters/` converts unified requests to wire APIs. `native/` wraps real SDK HTTP calls and owns native stream lifetime.
`central.py` publishes and reads shared configuration. `runtime.py` writes expiring call/worker observations.
`tracking.py` prepares usage records and rollup queries. An application callback can export some attempt paths to another store.
`cli.py`, `templates/`, and `ui/` support configuration and administration. `utils/logger.py` supplies log handlers.
Tests use controlled providers; experiments/examples can make live calls. Packaging keeps the SDKs and UI optional.

### Which data moves where

Prompts, files, and provider credentials go from application memory to the selected provider as required by its API.
Quota plans, version checks, usage counters, and runtime identities go to Redis when configured.
The admin browser reads and edits config through the Python server; it does not receive application prompt payloads through runtime data.
An external SQL database is not built in. Your callback can write records to a store you operate.
The deployment/network/identity stack used by a production caller is not shown in this repo.

### Essential invariants

Reserve before calling. Select and reserve against the same shared state. Refund to the source that paid.
Keep native stream holds until completion or close. Settle each hold once, with bounded replay protection in Redis.
Use Redis for independent workers sharing quota; separate local clients do not coordinate automatically.
Configuration updates must retain debt and the cleanup context of existing holds.
Unknown provider usage may remain estimated. A successful model answer does not imply an external storage callback succeeded.


## What comes out

A unified response includes text, served model/deployment/provider, usage, optional cost, attempts, timing, truncation, parsed data, and raw result.
Native SDKs keep their own response shapes. Usage and runtime views explain accounting and liveness through separate records.

## Failure and edge cases

Full routes can wait or spill to another route/fallback. Provider failures can move routing onward; malformed requests stop.
Cancellation may leave upstream work running. Cleanup releases slots while retaining conservative usage.
Redis, provider HTTP, runtime reporting, and application sinks have separate failure boundaries; there is no transaction spanning all four.

## Next

- [Install, configure, and make your first call](01-setup-and-first-call.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What problem does tokenjuggler solve?
2. **Easy.** What identifies the route that served an answer?
3. **Medium.** Why must multiple workers share Redis?
4. **Medium.** What happens before an eligible provider is called?
5. **Hard.** Why can a stream keep a slot after its headers arrive?
6. **Hard.** Why is there no single transaction for a full call?

<details>
<summary>Check your answers</summary>

1. **Easy.** Routing calls while coordinating quotas and usage. The client composes routing, limiter, adapters, and tracking inside the app. [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48)

2. **Easy.** The deployment on the response. Response includes the actual served deployment, not just the requested model. [src/tokenjuggler/types.py:142](../src/tokenjuggler/types.py#L142)

3. **Medium.** Independent local counters cannot enforce one combined quota. Shared accounting coordinates attempts; local state alone is independent. [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48)

4. **Medium.** The limiter reserves every required quota scope. Admission precedes remote quota consumption. [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263)

5. **Hard.** The provider stream is still active and needs ownership. Headers begin a stream response; finalization owns settlement. [src/tokenjuggler/native/transport.py:329](../src/tokenjuggler/native/transport.py#L329)

6. **Hard.** Provider work, Redis, and external sinks are separate operations. Redis atomicity covers accounting operations, not remote generation or callback storage. [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182)

</details>
