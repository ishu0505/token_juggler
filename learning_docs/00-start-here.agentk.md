---
title: "Start here: a complete learning path"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: [".agents/kit/check.sh", "src/tokenjuggler/cli.py", "src/tokenjuggler/client.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/registry.py", "src/tokenjuggler/ui/server.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Start here: a complete learning path

## Simple summary

This learning set explains setup, usage, internals, storage, and operations from the checked-in code.
Read the overview first, then follow the numbered chapters. Each chapter has a concrete example, an exact code path, failure cases, and six questions.
The interactive version follows the same text with clickable diagrams and step-through examples.

## A concrete example

For an invented new teammate, the goal is to explain one `demo` request from startup to shutdown.
First make a local configuration. Then trace admission, provider execution, settlement, and the UI's view of the same call.
Return to the Redis chapter when you need to explain which data changes and who changes it.

## The exact path

1. **Understand the public boundary.** Read the overview and distinguish the application, provider, Redis, and optional admin server. Code: [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48).
2. **Complete setup and configuration.** Follow chapters 01–02, with a real provider ID and credentials supplied outside the examples. Code: [src/tokenjuggler/registry.py:160](../src/tokenjuggler/registry.py#L160).
3. **Trace execution and stored state.** Follow chapters 03–08 for routing, quota, live config, tasks, native streams, and tracking. Code: [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263).
4. **Operate and change the system.** Follow chapters 09–11 for UI/runtime, diagnosis, tests, experiments, and package boundaries. Code: [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162).

## Diagram

```mermaid
flowchart TD
    n0["Understand the public boundary"]
    n1["Complete setup and configuration"]
    n0 --> n1
    n2["Trace execution and stored state"]
    n1 --> n2
    n3["Operate and change the system"]
    n2 --> n3
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Reading order

- [From a model request to a tracked response](00-overview.agentk.md): Tokenjuggler is a Python library for routing model calls and sharing quota safely.
- [Install, configure, and make your first call](01-setup-and-first-call.agentk.md): Tokenjuggler runs inside your Python application. It needs a configuration and the SDK for each provider you use.
- [Turn configuration into usable routes](02-configuration-and-registry.agentk.md): Configuration describes accounts, logical models, deployments, limits, and projects.
- [Route a request, wait, and fail over](03-routing-and-request-flow.agentk.md): The unified client accepts text or typed content parts. The router finds a capable route and reserves quota before the provider call.
- [How Redis stores and protects shared quota](04-redis-and-quota-storage.agentk.md): Redis is the shared state store. It holds quota debt, concurrency leases, configuration, usage, and runtime observations.
- [Publish configuration and follow live changes](05-central-configuration-flow.agentk.md): Central configuration lets workers share one published YAML document in Redis.
- [Share capacity between projects and tasks](06-projects-and-task-budgets.agentk.md): A project names the application using a shared account. A task names a workload within that project.
- [Call providers through adapters or native SDKs](07-provider-adapters-and-native-streams.agentk.md): The unified API translates shared request types through provider adapters.
- [Record usage, calculate cost, and export records](08-usage-cost-and-external-storage.agentk.md): The tracker turns provider attempts into stored usage and cost totals.
- [How the admin UI reads and changes shared state](09-admin-ui-and-runtime.agentk.md): The optional UI is a browser page served by a FastAPI application.
- [Run workers, diagnose failures, and recover state](10-operations-and-troubleshooting.agentk.md): Operate tokenjuggler as part of each application. Share Redis when replicas share provider quota.
- [Verify behavior and change the library safely](11-tests-experiments-and-development.agentk.md): Tests check routing and accounting with controlled providers and fake Redis.

### Pick a path for your role

- Application developer: overview → setup → configuration → routing → providers/native streams → usage → operations.
- Platform administrator: overview → setup → Redis → central configuration → projects/tasks → UI/runtime → operations.
- Library contributor: read all chapters, then use the tests/development chapter to choose contract tests.

### Coverage and source map

The configuration chapter covers `settings.py` and `registry.py`. Routing covers `client.py`, `types.py`, `estimate.py`, and `router.py`.
Redis covers `limiter/__init__.py`, `limiter/backend.py`, and all four Lua files.
Central changes cover `central.py`; tasks explain context and cross-route policy; provider/native chapters cover all adapters and transport wrappers.
Usage covers `tracking.py`; UI covers `ui/server.py`, its static page, and `runtime.py`.
Setup/operations cover `cli.py`, templates, and logging. Development covers tests, examples, experiments, public exports, CI, and release workflow.
Empty `__init__.py` resource markers do not need separate lessons; their containing components are covered here.
Existing human-written guides remain in `src/tokenjuggler/docs/`. These learning docs do not replace or modify them.

### How to keep this set current

Each file records `source_paths` and `source_commit`. Docs-sync can compare those sources with the document baseline.
Refresh learning text before syncing interactive pages. Interactive pages follow the text; they do not independently redefine the implementation.
Code references point to checked-in symbols and line numbers at this baseline. Future code edits may move those lines.
The examples use invented identities. Real provider access, pricing, cloud deployment, and recovery guarantees must be checked in your own environment.


## What comes out

You should be able to trace a user call, name the data owners, explain quota failure versus provider failure, and identify a suitable test for a change.
Open [the interactive index](interactive_l_docs/index.html) to use the same learning path as local HTML pages.

## Failure and edge cases

A passing docs check does not prove that every subject has enough teaching detail; this index makes the intended coverage explicit.
A current HTML marker means it matches the learning-doc source commit, not that a real deployment has been tested.
Treat examples marked invented as teaching inputs, not known working provider model IDs.

## Next

- [From a model request to a tracked response](00-overview.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What is the learning set intended to teach?
2. **Easy.** Where should a new user begin?
3. **Medium.** Which chapter explains how state changes during admission?
4. **Medium.** What should happen before refreshing interactive pages?
5. **Hard.** Why are real production recovery settings not claimed here?
6. **Hard.** Why does a passing mechanical check not prove coverage?

<details>
<summary>Check your answers</summary>

1. **Easy.** How to set up, use, trace, and operate the library. The client is an in-process routing library; the chapters follow its real boundaries. [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48)

2. **Easy.** With the overview and complete first-call setup. First establish valid local config and route readiness. [src/tokenjuggler/cli.py:70](../src/tokenjuggler/cli.py#L70)

3. **Medium.** The Redis and quota storage chapter. Limiter and backend sources define shared admission state. [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263)

4. **Medium.** Refresh the learning text against the code. Interactive content derives from reviewed learning text; behavior is defined by the code. [src/tokenjuggler/client.py:203](../src/tokenjuggler/client.py#L203)

5. **Hard.** The library does not define the full deployment infrastructure. The connection factory creates a client, not a hosting or backup stack. [src/tokenjuggler/limiter/backend.py:151](../src/tokenjuggler/limiter/backend.py#L151)

6. **Hard.** It checks structural rules rather than teaching every behavior. Coverage requires matching concepts to code paths; the check script cannot replace reading them. [.agents/kit/check.sh:1](../.agents/kit/check.sh#L1)

</details>
