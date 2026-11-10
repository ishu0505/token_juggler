---
title: "Run workers, diagnose failures, and recover state"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/central.py", "src/tokenjuggler/cli.py", "src/tokenjuggler/client.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/limiter/lua/acquire.lua", "src/tokenjuggler/router.py", "src/tokenjuggler/ui/server.py", "src/tokenjuggler/utils/logger.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Run workers, diagnose failures, and recover state

## Simple summary

Operate tokenjuggler as part of each application. Share Redis when replicas share provider quota.
Observe routing failures, waits, usage estimates, and worker versions separately.
The repository supplies a management UI and CLI, but not a complete production hosting stack.

## A concrete example

These invented diagnostics assume the tutorial namespace has already been published:

```sh
uv run tokenjuggler --central --namespace tutorial --project tutorial-app check
uv run tokenjuggler --central --namespace tutorial projects
uv run tokenjuggler --central --namespace tutorial usage --all --since 24h
uv run tokenjuggler --namespace tutorial config show
uv run tokenjuggler --namespace tutorial config pull -o tutorial-recovery.yaml
```

Use `usage --granularity day --since 30d` for older retained daily totals. A 30-day hourly query cannot recover expired hourly buckets.
These commands do not send generation calls. `verify` is a separate, explicitly live diagnostic.

## The exact path

1. **Choose matching shared state.** Each replica connects to the same Redis and namespace, with the intended project and its own provider credential environment. Code: [src/tokenjuggler/client.py:114](../src/tokenjuggler/client.py#L114).
2. **Inspect route readiness.** `cmd_check()` lists disabled or unavailable deployments and missing SDK/credential reasons. Code: [src/tokenjuggler/cli.py:70](../src/tokenjuggler/cli.py#L70).
3. **Separate waits from provider errors.** Router exceptions carry attempts; successful responses include queue, limiter, provider, and settlement timings. Code: [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94).
4. **Inspect accounting and versions.** Usage queries read retained rollups. Runtime observations compare worker versions with the published version. Code: [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162).
5. **Correct and publish settings.** Validated push updates central configuration; expected-version checks protect concurrent edits. Code: [src/tokenjuggler/central.py:71](../src/tokenjuggler/central.py#L71).
6. **Shut down cleanly.** `aclose()` stops polling/heartbeats and closes streams, native SDKs, adapters, runtime observations, and the backend. Code: [src/tokenjuggler/client.py:298](../src/tokenjuggler/client.py#L298).

## Diagram

```mermaid
flowchart TD
    n0["Choose matching shared state"]
    n1["Inspect route readiness"]
    n0 --> n1
    n2["Separate waits from provider errors"]
    n1 --> n2
    n3["Inspect accounting and versions"]
    n2 --> n3
    n4["Correct and publish settings"]
    n3 --> n4
    n5["Shut down cleanly"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Failure symptoms and next checks

- No usable route: run `check` in the worker environment, then inspect provider IDs, missing SDKs, and credential variable names.
- `NoCapableDeployment`: compare input parts and schema needs with each route's capabilities. Installing a credential cannot add unsupported input support.
- `QuotaExceeded` with quiet providers: inspect project/task ceilings, reserved pools, strict output reservation size, and wait budget.
- Provider 429: check whether configured limits match real account limits and whether traffic outside tokenjuggler also consumes them. Inspect route cooldown.
- `AllRoutesFailed`: read the attempts and repair auth, endpoint, model access, or provider outage causes.
- Native SDK 429: inspect its transport quota response and compatible routes; native failure shapes differ from unified exceptions.
- Worker behind published version: check Redis connectivity and reload logs. Disabling idle polling still leaves generation checks.
- Empty usage query: check namespace, project filter, granularity, retention, and whether attempts settled.
- Runtime unavailable: check that UI and applications use the same Redis/namespace; local memory cannot be read across processes.

### Connection and failure boundaries

Use a long-lived client to reuse pools. The default Redis connection limit is 512, configured by `RedisBackend.from_url()`.
The Redis connection factory uses the ordinary asyncio Redis client. Cluster redirects and rotating cloud identity credentials need additional integration.
The repo's cloud guide describes architectural portability, not verified deployments on every managed product.
Actual VM/container/network, certificate, secret-manager, and Redis failover settings are not shown in this repo.

Admission and settlement require Redis when using the shared backend. Failure does not safely grant local quota.
If settlement fails after provider work, an exception can reach the caller even though provider work occurred.
Retrying the whole user request can therefore repeat provider work; settlement deduplication protects a hold, not a user job.
Lease renewal failure cancels a held local call or closes its stream rather than continuing without ownership.
The package does not implement a durable work queue or crash-time replay of all unsettled attempts.

### Redis recovery and storage limits

Back up the central YAML outside Redis. `config pull` is one way to save its current text; version it through your normal process.
If Redis loses state, central workers need a valid published config and quota debt/history may be gone.
Do not clear accounting keys as a normal fix for blocked calls: doing so can create quota room that the provider does not have.
Persistence, eviction policy, backup verification, and managed failover are deployment responsibilities, not configured by the library.
Choose and test them against your own recovery requirements. No production recovery time is established by this repo.

### Logs and data handling

`utils/logger.py` installs a stream handler at INFO when a named logger has no handlers and disables propagation for that logger.
Logs distinguish reload failures, unavailable routes, provider cooldowns, lost leases, and callback failures.
Runtime data omits prompt payloads, but attempt records can include truncated provider error strings.
Treat logs and application-owned sinks according to the information your provider errors may contain.


## What comes out

The desired outcome is a diagnosis tied to one layer: readiness, quota, provider, configuration, observation, or external sink.
Preserve the namespace, route, task, attempts, and timing context when investigating a failure.

## Failure and edge cases

One worker can be healthy while another lacks credentials. A UI heartbeat does not prove provider access.
A successful provider response does not prove settlement or an external sink succeeded.
No measured latency guarantee, managed Redis recovery procedure, or deployed cloud identity setup is established by this learning set.

## Next

- [Verify behavior and change the library safely](11-tests-experiments-and-development.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What must replicas share to enforce one quota?
2. **Easy.** Which diagnostic avoids a live generation call?
3. **Medium.** What should you inspect when providers are idle but admission blocks?
4. **Medium.** What happens after concurrency lease renewal fails?
5. **Hard.** Why is clearing Redis counters a risky recovery shortcut?
6. **Hard.** Why can retrying a request after settlement failure duplicate work?

<details>
<summary>Check your answers</summary>

1. **Easy.** The accounting Redis endpoint and namespace. Shared keys are the coordination point; separate local state is independent. [src/tokenjuggler/limiter/__init__.py:106](../src/tokenjuggler/limiter/__init__.py#L106)

2. **Easy.** Checking configured route readiness. check reads registry state; verify invokes adapters. [src/tokenjuggler/cli.py:70](../src/tokenjuggler/cli.py#L70)

3. **Medium.** Reservations, project/task limits, and the output cap. Admission can block on internal scopes and reserved capacity before HTTPS. [src/tokenjuggler/limiter/__init__.py:196](../src/tokenjuggler/limiter/__init__.py#L196)

4. **Medium.** The local held call stops or its stream closes. The renewal loop fails closed rather than continuing without a slot. [src/tokenjuggler/limiter/__init__.py:316](../src/tokenjuggler/limiter/__init__.py#L316)

5. **Hard.** It erases debt while provider quota may remain consumed. Accounting state cannot be discarded without changing admission behavior. [src/tokenjuggler/limiter/lua/acquire.lua:1](../src/tokenjuggler/limiter/lua/acquire.lua#L1)

6. **Hard.** The provider may have completed before accounting failed. Provider work and Redis settlement are separate operations. [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182)

</details>
