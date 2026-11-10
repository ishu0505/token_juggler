---
title: "Turn configuration into usable routes"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/docs/configuration.md", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/registry.py", "src/tokenjuggler/settings.py", "src/tokenjuggler/types.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Turn configuration into usable routes

## Simple summary

Configuration describes accounts, logical models, deployments, limits, and projects.
The settings models validate that description. The registry resolves it into usable routes.
A deployment is one provider route to one logical model. Validation and readiness are separate checks.

## A concrete example

This invented fragment extends the complete `demo.yaml` in chapter 01:

```yaml
defaults:
  headroom: 0.95
  limits: {rpm: 100, input_tpm: 20000}
models:
  demo:
    family: gpt
    max_output_tokens: 64
    deployments:
      - account: primary
        model_id: replace-with-accessible-model-id
        limits: {rpm: 20}
```

The route keeps the default `input_tpm` while overriding `rpm`. Its deployment ID is `demo@primary`.

## The exact path

1. **Parse YAML.** `parse_config()` uses safe YAML parsing and validates the result as `Config`. Code: [src/tokenjuggler/settings.py:369](../src/tokenjuggler/settings.py#L369).
2. **Check references and budgets.** `Config` checks account, fallback, and deployment references. Project validators check caps and task reserves. Code: [src/tokenjuggler/settings.py:327](../src/tokenjuggler/settings.py#L327).
3. **Resolve each deployment.** `Registry._build()` combines model settings, deployment overrides, defaults, and provider API choices. Code: [src/tokenjuggler/registry.py:160](../src/tokenjuggler/registry.py#L160).
4. **Resolve credentials and endpoints.** The registry reads the named environment variables. Missing required values make a deployment unavailable. Code: [src/tokenjuggler/registry.py:232](../src/tokenjuggler/registry.py#L232).
5. **Filter a request.** `Request.required_capabilities()` derives input requirements. `Deployment.supports()` compares these with route capabilities. Code: [src/tokenjuggler/types.py:97](../src/tokenjuggler/types.py#L97).

## Diagram

```mermaid
flowchart TD
    n0["Parse YAML"]
    n1["Check references and budgets"]
    n0 --> n1
    n2["Resolve each deployment"]
    n1 --> n2
    n3["Resolve credentials and endpoints"]
    n2 --> n3
    n4["Filter a request"]
    n3 --> n4
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Configuration groups

`namespace` isolates Redis configuration, quota, and usage. `redis` chooses the local-file client's backend URL.
`accounts` defines provider identity and credential variable names. `models` defines family, capabilities, deployments, prices, and routing.
`defaults` controls headroom, reservation mode, rate window, retries, waits, timeouts, and cooldowns.
`estimation` controls pre-call token guesses. `projects` adds deployment fractions and absolute project/task budgets.

### Override order

`Limits.merged()` applies explicitly set deployment fields over default limits. An explicit zero disables that kind.
Deployment price overrides model price. Deployment reservation/window override defaults.
Model output cap overrides the default output cap; a call can supply its own output cap.
Account-wide limits are additional shared checks. They do not replace deployment limits.
Project deployment overrides sit over project-wide `cap`, `reserve`, and `lend_idle`.

### Readiness is not schema validity

Unknown YAML fields are rejected. Unknown referenced accounts and fallback names are rejected.
A disabled deployment, missing SDK, unsupported default provider/family pair, or missing credential is recorded in `registry.unavailable`.
The registry can therefore contain a logical model with no usable deployments.
TEXT is always included in model capabilities. A deployment subtracts `exclude_capabilities`.
Setting `thinking` does not itself add REASONING to `Request.required_capabilities()` in the current implementation.

### Credentials by provider

OpenAI, Bedrock, AI Studio, and Anthropic use `api_key_env`. Bedrock also needs `region` for the default endpoint.
Databricks uses `host_env` and `token_env`. Vertex uses `project_env` or a project ID in service-account JSON, plus optional `credentials_json_env` and `location`.
Vertex defaults its location to `global`. Omitting explicit service-account credentials lets its SDK use Application Default Credentials.
An explicit `base_url` overrides the default URL. Merely naming an environment variable does not prove its secret can access the remote model.

### Estimation settings

Text uses `chars_per_token: 3.5`. Family-specific PDF/image/audio guesses and video size guesses supplement it.
`safety_multiplier: 1.15` rounds estimates upward. `bytes_per_token_other: 4` handles unknown binary formats.
`output_ratio: 0.4` and `output_floor: 256` affect estimate-mode output reservations.
These are arithmetic heuristics, not provider tokenizers. Chapter 03 follows their use.

For every schema field and its default, use the existing [configuration reference](../src/tokenjuggler/docs/configuration.md) alongside [the settings models](../src/tokenjuggler/settings.py).
That human-written reference currently omits `bytes_per_token_other`; its default is 4 as explained above.


## What comes out

The registry exposes `models`, usable `deployments`, and `unavailable` reasons.
Credentials stay in process memory. The central YAML stores names of credential variables, not their values.

## Failure and edge cases

A schema-valid file can still have zero usable routes. A misspelled model name raises a useful `KeyError` when looked up.
Changing `namespace` creates separate accounting; it does not migrate existing state.
Do not assume a positive cap is a reservation. A cap limits use; a reserve protects capacity.

## Next

- [Route a request, wait, and fail over](03-routing-and-request-flow.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What is a deployment?
2. **Easy.** What does the registry produce?
3. **Medium.** An override sets rpm only. What happens to default input_tpm?
4. **Medium.** What happens when a route lacks its required API key?
5. **Hard.** Why is changing namespace a quota-relevant action?
6. **Hard.** Why can valid YAML still fail to serve a PDF request?

<details>
<summary>Check your answers</summary>

1. **Easy.** One model route on one configured account. A Deployment carries model ID, account, credentials, limits, and protocol. [src/tokenjuggler/registry.py:93](../src/tokenjuggler/registry.py#L93)

2. **Easy.** Usable routes plus reasons for unavailable routes. The registry resolves configuration; it does not invoke providers. [src/tokenjuggler/registry.py:160](../src/tokenjuggler/registry.py#L160)

3. **Medium.** It remains unless explicitly overridden. Limits merge field by field, not as a replacement object. [src/tokenjuggler/settings.py:101](../src/tokenjuggler/settings.py#L101)

4. **Medium.** It is listed as unavailable with a reason. Readiness failures are recorded separately from schema errors. [src/tokenjuggler/registry.py:160](../src/tokenjuggler/registry.py#L160)

5. **Hard.** All shared state uses namespace-prefixed keys. Different key prefixes isolate counters rather than preserving old debt. [src/tokenjuggler/limiter/__init__.py:106](../src/tokenjuggler/limiter/__init__.py#L106)

6. **Hard.** Its usable routes may lack the needed capability. Schema validity does not guarantee a capable usable route. [src/tokenjuggler/types.py:97](../src/tokenjuggler/types.py#L97)

</details>
