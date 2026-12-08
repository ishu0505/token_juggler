---
title: "Verify behavior and change the library safely"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: [".github/workflows/ci.yml", ".github/workflows/release.yml", "examples/live_limits.py", "experiments/latency_experiment.py", "experiments/run_experiment.py", "pyproject.toml", "src/tokenjuggler/__init__.py", "src/tokenjuggler/templates/__init__.py", "tests/__init__.py", "tests/conftest.py", "tests/test_adapters.py", "tests/test_central.py", "tests/test_config.py", "tests/test_estimate.py", "tests/test_limiter.py", "tests/test_load.py", "tests/test_native.py", "tests/test_project_quotas.py", "tests/test_router.py", "tests/test_stream_lifecycle.py", "tests/test_tasks.py", "tests/test_ui.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Verify behavior and change the library safely

## Simple summary

Tests check routing and accounting with controlled providers and fake Redis.
Live experiments measure real routes and can spend money or alter their configured Redis namespace.
CI checks supported Python versions and optional dependency packaging.
Use the tests that exercise a changed contract, and keep live experiments separate from offline checks.

## A concrete example

From this repository, run the existing offline checks:

```sh
uv sync --locked
uv run ruff check src tests
uv run pytest -q
sh .agents/kit/check.sh
```

For a focused iteration:

```sh
uv run pytest -q tests/test_limiter.py tests/test_tasks.py tests/test_stream_lifecycle.py
uv build
```

These commands are examples of the development workflow. They do not authorize running the live experiment scripts.

## The exact path

1. **Create controlled configuration.** `make_registry()` supplies small configurations and invented credentials for tests. Code: [tests/conftest.py:11](../tests/conftest.py#L11).
2. **Exercise both accounting backends.** The `backend` fixture parameterizes in-process storage and fakeredis. The Lua extra lets fake Redis execute the real scripts. Code: [tests/conftest.py:37](../tests/conftest.py#L37).
3. **Replace remote providers.** `FakeAdapter` returns controlled usage or failures; native/adapter tests use mock HTTP transports. Code: [tests/test_router.py:24](../tests/test_router.py#L24).
4. **Test lifecycle boundaries.** Stream tests verify held slots, cancellation, renewals, and shutdown. Task tests verify live-change debt and repeated settlement. Code: [tests/test_stream_lifecycle.py:14](../tests/test_stream_lifecycle.py#L14).
5. **Check the package contract.** CI builds distributions, imports the core without optional SDK/UI packages, and checks all extras in fresh environments. Code: [.github/workflows/ci.yml:1](../.github/workflows/ci.yml#L1).
6. **Interpret live measurements separately.** Experiment scripts record samples and summaries for their configured routes. Their observed latencies are not general guarantees. Code: [experiments/latency_experiment.py:102](../experiments/latency_experiment.py#L102).

## Diagram

```mermaid
flowchart TD
    n0["Create controlled configuration"]
    n1["Exercise both accounting backends"]
    n0 --> n1
    n2["Replace remote providers"]
    n1 --> n2
    n3["Test lifecycle boundaries"]
    n2 --> n3
    n4["Check the package contract"]
    n3 --> n4
    n5["Interpret live measurements separately"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Test map

`test_config.py` covers settings, registry readiness, credential failures, and override rules.
`test_estimate.py` checks file/token heuristics and reservation modes.
`test_limiter.py` covers admission, waiting reasons, rate refill, concurrency, and settlement.
`test_project_quotas.py` checks reserve ownership, shared/lent pools, caps, and source refunds.
`test_tasks.py` covers task policies, shared attempt budgets, context isolation, config changes, and lost-ack settlement.
`test_router.py` checks failover, fallback, capabilities, retries, usage, and errors.
`test_adapters.py` checks provider payloads and error translation without actual provider calls.
`test_native.py` checks real SDK calls with controlled upstream transports.
`test_stream_lifecycle.py` checks native/unified cleanup and lease behavior.
`test_central.py` checks publish, conflicts, rollback, reload, and namespace handling.
`test_ui.py` checks validation, saving, publishing, runtime, and guide availability.
`test_load.py` checks rate behavior under generated concurrent calls using fake providers; it is not a production traffic test.

### Add or change a provider route

For a provider speaking an existing wire API, first inspect `Provider`, `DEFAULT_API`, credential resolution, and endpoint construction.
Add the account/deployment configuration and ensure the matching SDK remains optional.
A new wire API additionally needs a `WireApi` value, adapter mapping, payload/result/error conversion, and suitable native endpoint handling if supported.
Match estimator assumptions and capability exclusions to what that route can actually carry.
Extend controlled configuration, adapter, router, and native tests as appropriate. A live smoke result cannot replace accounting tests.
Update templates and the UI provider-field metadata when exposing the route in those entry points.

### Examples and saved experiments

`examples/live_limits.py` calls real native/unified providers and clears selected test-namespace keys. Its model IDs are historical examples.
`experiments/run_experiment.py` clears its configured namespace and records per-call routes, failures, tokens, and latency.
`latency_experiment.py` interleaves direct, unified, and native requests in Part A. Part B uses a fake provider with real Redis to isolate local overhead.
Inspect and isolate their configuration before any future run. This documentation task does not execute them.
The ledger points to saved historical results. It does not establish today's provider availability or pricing.

### Packaging and releases

The package entry point is `tokenjuggler:main`; `__init__.py` exposes public aliases, types, and routing exceptions.
`pyproject.toml` defines core dependencies and optional provider/UI extras. The build backend is uv_build.
CI runs Python 3.12 and 3.13. Its package job checks the core stays importable without OpenAI/FastAPI and that all extras install.
The release workflow checks a `v*` tag against the package version, tests/builds, publishes to TestPyPI, verifies installation, then publishes to PyPI.
Remote trusted-publisher permissions and environment-review configuration are not shown by the workflow file itself.


## What comes out

Offline tests report controlled contract behavior. CI additionally checks distribution boundaries.
Live experiment JSON contains observed samples for a specific run; it does not prove all deployments or clouds behave the same way.

## Failure and edge cases

fakeredis is not a managed Redis failover/cluster test. A fake provider cannot prove real remote account access.
Do not add SDK imports to core-only entry points. Do not use a live experiment that clears keys against shared production accounting.
Packaging success does not establish that trusted publishing is configured remotely.

## Next

- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** Why use a fake provider in offline tests?
2. **Easy.** Why test both backends with the same fixture?
3. **Medium.** What should a new native stream change preserve?
4. **Medium.** Why check a core-only package installation?
5. **Hard.** Why can historical experiments not promise future latency?
6. **Hard.** Why inspect an experiment before running it against Redis?

<details>
<summary>Check your answers</summary>

1. **Easy.** To control results and failures without remote model calls. FakeAdapter supplies deterministic usage and errors without provider access. [tests/test_router.py:24](../tests/test_router.py#L24)

2. **Easy.** To compare accounting behavior across local and Redis implementations. The parameterized fixture exercises both implementations. [tests/conftest.py:37](../tests/conftest.py#L37)

3. **Medium.** Slots remain held until stream completion or cleanup. Lifecycle tests enforce ownership across consumption and close. [tests/test_stream_lifecycle.py:14](../tests/test_stream_lifecycle.py#L14)

4. **Medium.** To keep provider SDKs and the UI optional. The package smoke job verifies optional dependency boundaries. [.github/workflows/ci.yml:1](../.github/workflows/ci.yml#L1)

5. **Hard.** They measure particular routes and conditions at one time. Samples are run-specific observations, not universal service guarantees. [experiments/latency_experiment.py:102](../experiments/latency_experiment.py#L102)

6. **Hard.** Its setup can clear accounting keys in the selected namespace. The run script explicitly deletes matching keys before calls. [experiments/run_experiment.py:35](../experiments/run_experiment.py#L35)

</details>
