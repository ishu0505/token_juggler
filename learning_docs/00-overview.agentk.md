---
title: From a model request to a tracked response
units: [src/tokenjuggler, tests, experiments]
source_paths: [src/tokenjuggler/client.py, src/tokenjuggler/router.py, src/tokenjuggler/types.py, src/tokenjuggler/adapters/__init__.py, tests/conftest.py]
source_commit: e1b86e850bf057325ff1f4eec9c2e6f2b6556916
---

# From a model request to a tracked response

## Simple summary

Tokenjuggler routes model requests across configured provider deployments.
A deployment is one provider route to a model, with credentials and quota settings.
The client accepts text or typed content parts and returns a response with usage and routing details.
Quota admission reserves capacity before a provider call starts.
A local backend counts quota within one process; Redis lets several processes share accounting.

## A concrete example

This example is invented. Assume a local configuration defines the logical model `demo-model` and its provider deployments.

```python
from tokenjuggler import TokenJuggler

async def example():
    async with TokenJuggler.from_config("demo.yaml", project="demo-service") as client:
        response = await client.generate(
            "demo-model", "Name a planet.", max_output_tokens=32,
        )
        print(response.text, response.deployment, response.usage)
```

The model name identifies the requested model. The returned deployment identifies the route that served it.
The example needs a real configuration and credentials before it can call a provider.

## The exact path

1. [`TokenJuggler.from_config()`](../src/tokenjuggler/client.py#L105) loads YAML and constructs the client. A missing file raises a configuration error.
2. [`TokenJuggler.generate()`](../src/tokenjuggler/client.py#L203) converts text to content parts, resolves task identity and checks task policy. A central client reloads configuration first.
3. The same method starts a runtime observation and calls the router with the remaining wait budget. Configuration changes trigger a reload and another admission attempt.
4. [`Router.generate()`](../src/tokenjuggler/router.py#L94) filters routes by required capabilities and estimates the reservation cost. No capable route raises `NoCapableDeployment`.
5. The router asks the limiter to select and reserve a route. Full routes can wait within the budget; failed routes can lead to another deployment or fallback model.
6. [`Router._attempt()`](../src/tokenjuggler/router.py#L182) invokes the selected provider adapter, settles the reservation and writes a usage record. Provider error types determine whether another route can help.
7. The router builds a [`Response`](../src/tokenjuggler/types.py#L142) with text, actual model, deployment, usage, cost and attempts. The client closes its runtime observation in a finally block.
8. [`TokenJuggler.aclose()`](../src/tokenjuggler/client.py#L298) stops background tasks, closes streams and owned clients, then closes adapters and the backend.

## Diagram

```mermaid
flowchart TD
    A[Text or content parts] --> B[Client: configuration and task policy]
    B --> C[Router: capable deployments]
    C --> D[Limiter: select and reserve]
    D -->|Admitted| E[Provider adapter]
    D -->|Full| F[Wait within budget]
    F --> D
    D -->|Configuration changed| B
    E -->|Success| G[Settle actual usage and record attempt]
    G --> H[Response and runtime cleanup]
    E -->|Retryable route error| I[Settle failed attempt]
    I --> C
    E -->|Cancellation or unexpected error| J[Conservative settlement and cleanup]
    C -->|No capable route| K[Routing error and runtime cleanup]
    F -->|Budget exhausted| K
    C -->|Every route failed| K
```

## What comes out

For the invented request, `response.text` might contain `Mars`.
The response also identifies the model and deployment that actually served it.
`response.usage` contains input and output token counts. Cost can be absent when no price is configured.
`response.attempts` records the routes tried, and `response.timings` records measured routing phases.
These fields are defined in [`Response`](../src/tokenjuggler/types.py#L142).

## Failure and edge cases

A full route does not mean the provider failed. The router waits for capacity only within the configured wait budget.
A bad request is raised rather than retried across routes. Rate limits and transient route errors can lead to failover.
Same-route retries require the retry setting; default routing avoids repeating failed routes.

Cancellation does not prove the provider consumed no tokens. The router can retain reserved usage while releasing concurrency holds.
Native streams have a separate transport path. They must finish or close so their holds can settle.
This overview follows the unified generate path; it does not describe every native transport branch.

The local backend cannot enforce a quota across several processes. Use a shared Redis backend for that case.
The optional admin UI manages configuration and reads runtime data; model calls still originate in the library client.
Production callers and infrastructure are not shown in this repo.

## Next

- [Package map](../src/tokenjuggler/AGENTS.md): choose the next code area.
- [Package guide](../src/tokenjuggler/README.agentk.md): accounting and configuration boundaries.
- [Test guide](../tests/README.agentk.md): offline checks and backend parity.
- [User guides](../src/tokenjuggler/docs/README.md): local and shared configuration examples.
- [Experiment ledger](../experiments/EXPERIMENTS.agentk.md): historical measurements; no new live calls ran during setup.

## Quiz

1. **Easy.** What problem does the library solve when one model has several provider routes?
2. **Easy.** What does a successful unified request return besides text?
3. **Medium.** Why does the limiter reserve capacity before the adapter sends the request?
4. **Medium.** What happens when every capable route is full but capacity may return soon?
5. **Hard.** Why can cancellation keep token charges while releasing concurrency holds?
6. **Hard.** What breaks if several processes use separate local backends for one shared provider quota?

<details>
<summary>Check your answers</summary>

1. **Easy.** It selects eligible routes and applies quota checks and failover. `Router.generate()` in `router.py:94` coordinates this. It does more than translate request formats.
2. **Easy.** It returns routing identity, usage, cost, attempts and timing fields. See `Response` in `types.py:142`. The requested model need not be the served fallback model.
3. **Medium.** Admission must succeed before a provider can consume capacity. See `Router.generate()` in `router.py:94`. Recording usage only afterward cannot prevent concurrent callers from overspending the same quota.
4. **Medium.** The router waits and retries admission within the wait budget. See `Router.generate()` in `router.py:94`. A full route does not automatically count as a failed provider attempt.
5. **Hard.** The provider may still generate tokens after the caller stops waiting. See the cancellation branch in `Router._attempt()` in `router.py:182`. Retaining estimated use does not require retaining an active concurrency slot forever.
6. **Hard.** Each process counts only its own requests, so the combined load can exceed the provider's shared limit. See backend selection in `TokenJuggler.__init__()` in `client.py:48`. Several clients alone do not create shared accounting.

</details>
