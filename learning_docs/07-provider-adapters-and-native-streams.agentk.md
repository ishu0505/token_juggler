---
title: "Call providers through adapters or native SDKs"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/adapters/__init__.py", "src/tokenjuggler/adapters/anthropic_messages.py", "src/tokenjuggler/adapters/base.py", "src/tokenjuggler/adapters/genai.py", "src/tokenjuggler/adapters/openai_responses.py", "src/tokenjuggler/native/__init__.py", "src/tokenjuggler/native/transport.py", "src/tokenjuggler/registry.py", "src/tokenjuggler/types.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Call providers through adapters or native SDKs

## Simple summary

The unified API translates shared request types through provider adapters.
Native clients keep the real provider SDK response types and route their HTTP requests underneath.
Both paths reserve quota first for recognized generation calls, but they have different retry and fallback behavior.
An open native stream owns its concurrency hold until it finishes or closes.

## A concrete example

This invented native example assumes chapter 01's `demo` route has a real provider model ID:

```python
client = tj.openai("demo")
with tj.task("interactive", job_id="stream-123"):
    async with client.responses.stream(
        model="demo", input="Name one planet.", max_output_tokens=32,
    ) as stream:
        async for event in stream:
            print(event.type)
```

The `interactive` task must be configured, as in chapter 06. Use the SDK's own stream context manager and close `tj` at application shutdown.
For Gemini use `tj.genai("demo-gemini")`; for Anthropic use `tj.anthropic("demo-claude")`, with matching configured models.

## The exact path

1. **Choose a wire adapter.** `default_adapters()` maps OpenAI Responses, Gemini Interactions/generateContent, and Anthropic Messages to adapter instances. Code: [src/tokenjuggler/adapters/__init__.py:26](../src/tokenjuggler/adapters/__init__.py#L26).
2. **Translate unified inputs.** Each adapter builds its provider request, sends it once, parses token usage, and classifies SDK errors. Code: [src/tokenjuggler/adapters/openai_responses.py:48](../src/tokenjuggler/adapters/openai_responses.py#L48).
3. **Construct a native client.** Native factories import optional SDKs, disable their ordinary retries, and inject a routing transport. Code: [src/tokenjuggler/native/__init__.py:30](../src/tokenjuggler/native/__init__.py#L30).
4. **Recognize a generation endpoint.** `RoutingCore.classify()` recognizes supported POST paths. Other requests use `_passthrough()`. Code: [src/tokenjuggler/native/transport.py:55](../src/tokenjuggler/native/transport.py#L55).
5. **Reserve and rewrite.** `_route_generation()` chooses same-wire-API deployments. `_rewrite()` replaces URL, authentication, model ID, and output cap. Code: [src/tokenjuggler/native/transport.py:105](../src/tokenjuggler/native/transport.py#L105).
6. **Manage stream lifetime.** `managed_stream()` finalizes once on exhaustion, close, or error. The finalizer settles reserved usage and releases the hold. Code: [src/tokenjuggler/native/transport.py:329](../src/tokenjuggler/native/transport.py#L329).

## Diagram

```mermaid
flowchart TD
    n0["Choose a wire adapter"]
    n1["Translate unified inputs"]
    n0 --> n1
    n2["Construct a native client"]
    n1 --> n2
    n3["Recognize a generation endpoint"]
    n2 --> n3
    n4["Reserve and rewrite"]
    n3 --> n4
    n5["Manage stream lifetime"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Provider mapping and shared types

GPT uses OpenAI Responses on OpenAI, Databricks, and Bedrock. Claude uses Anthropic Messages on Anthropic and Databricks.
Gemini uses Interactions on AI Studio and generateContent on Vertex/Databricks by default.
The protocol is selected in the registry; provider names alone do not make different wire APIs interchangeable.
Adapters return `AdapterResult(text, usage, truncated, raw)`. The router returns the public `Response`.
Provider SDK imports happen inside client builders so the core package can import without those extras.

### Payload and usage conversion

OpenAI's adapter builds Responses input blocks. It rejects audio/video as `UnsupportedInput` before sending.
Anthropic builds text/image/PDF blocks and its structured-output/thinking settings. Unsupported files fail before sending.
Gemini translates parts to its selected API. Its output accounting adds reported thought tokens to response tokens.
Anthropic input accounting adds cache read and cache creation tokens to uncached input. OpenAI reports cached input separately.
`Usage.output_tokens` includes reasoning; do not add `reasoning_tokens` a second time when computing totals.
Provider errors become `RateLimited`, `Transient`, `DeploymentError`, or `BadRequest` through `classify()`.
An unrecognized programming error is re-raised rather than hidden as a healthy failover.

### Native routing boundaries

Recognized paths include POST `/responses`, `/v1/messages`, `/interactions`, and model `:generateContent` / `:streamGenerateContent` paths.
Native routing considers deployments of the resolved model that speak the same wire API.
It does not traverse the unified router's fallback-model chain or apply the unified same-route retry policy.
Non-generation calls go to the first deployment through `_passthrough()`. That path does not reserve quota or write normal attempt tracking.
When all native routes are at quota without a prior response, the transport returns HTTP 429 for the SDK to interpret.
That differs from the unified `QuotaExceeded` exception.

### Streaming and cleanup

The transport counts native stream tokens at the reservation; it does not parse server-sent events for exact final usage.
It marks those usage records as estimated. Stream duration and concurrency ownership still follow the real stream lifetime.
The hold renews leases while the stream stays open. Lease loss closes the stream; it must not keep running without its slot.
Closing the client closes registered streams before closing SDKs and the backend.
OpenAI/Anthropic use the repo's httpx2 integration; Gen AI uses httpx. These transports share `RoutingCore`.


## What comes out

Unified calls return shared response objects. Native calls return their SDK's response objects or stream events.
The Redis usage records use the shared accounting shape for recognized generation attempts, including estimated stream usage.

## Failure and edge cases

Do not assume every SDK endpoint is quota-managed. Do not assume native and unified failover are identical.
An unclosed stream can keep slots until cleanup or lease failure; use a context manager.
Gen AI Interactions retry disabling depends on SDK internals. The adapter logs a warning if those internals move.
Native requests preserve their provider-specific error handling through SDK responses.

## Next

- [Record usage, calculate cost, and export records](08-usage-cost-and-external-storage.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What does an adapter translate?
2. **Easy.** What does a native call return?
3. **Medium.** Which native deployments can serve one generation attempt?
4. **Medium.** When is a native stream hold released?
5. **Hard.** Why can stream usage differ from exact provider usage?
6. **Hard.** Why should an SDK models-list call not be counted as managed generation?

<details>
<summary>Check your answers</summary>

1. **Easy.** Shared requests into one provider wire API. Adapters build requests and normalize results for the unified router. [src/tokenjuggler/adapters/base.py:28](../src/tokenjuggler/adapters/base.py#L28)

2. **Easy.** The provider SDK response or stream shape. Native routing operates under the SDK HTTP layer. [src/tokenjuggler/native/__init__.py:30](../src/tokenjuggler/native/__init__.py#L30)

3. **Medium.** Those of the resolved model with the same wire API. Candidates are filtered by API within one resolved model. [src/tokenjuggler/native/transport.py:105](../src/tokenjuggler/native/transport.py#L105)

4. **Medium.** When stream exhaustion or cleanup finalizes it. The wrapper owns settlement until the stream lifetime ends. [src/tokenjuggler/native/transport.py:329](../src/tokenjuggler/native/transport.py#L329)

5. **Hard.** The transport charges reserved tokens without parsing final events. Current native stream accounting is deliberately estimated. [src/tokenjuggler/native/transport.py:105](../src/tokenjuggler/native/transport.py#L105)

6. **Hard.** It takes a passthrough path without generation admission. Classification returns None for unsupported generation paths and methods. [src/tokenjuggler/native/transport.py:220](../src/tokenjuggler/native/transport.py#L220)

</details>
