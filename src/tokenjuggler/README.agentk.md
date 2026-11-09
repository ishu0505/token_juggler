# Package guide

For example, a service asks a logical model for a short answer. A deployment is one configured provider route to that model.
The library selects an eligible deployment, reserves quota, calls the provider and records usage.

## Public entry points

`client.py` defines `TokenJuggler`. `from_config()` loads local YAML.
`connect()` loads central configuration from Redis and starts runtime reporting.
`generate()` accepts text or typed parts. Native clients come from `openai()`, `genai()` and `anthropic()`.
Use `aclose()` or the asynchronous context manager to release owned resources.

## Routing and accounting

`router.py` filters deployments by capabilities and calls the limiter before sending a request.
Provider adapters convert requests and translate provider errors into shared error types.
Successful attempts settle actual token use. Failed attempts settle according to whether the request was sent.
Cancellation can retain estimated usage because the provider may still generate tokens.

`limiter/backend.py` defines the Redis and in-process backends.
The Redis backend loads the Lua files in `limiter/lua/`.
The test fixture in `../../tests/conftest.py` exercises both backends with the same tests.

## Configuration and runtime

`settings.py` validates YAML. `registry.py` resolves routes and credentials.
Central clients reload configuration before unified calls and when admission detects a version change.
Existing calls keep their original routing objects. Cleanup must retain the hold's accounting context.
`runtime.py` reports worker and call observations. `tracking.py` builds usage records and rollups.

## Checks

Run from the repository root:

```sh
uv run ruff check src tests
uv run pytest -q
uv build
```

Live experiments use credentials and can incur provider charges. The setup does not run them.
The admin UI is an optional interface over configuration and shared runtime data.
Production deployment details are not shown in this repo beyond the examples and human-written deployment guide.

## Further reading

Read `docs/README.md` to select a human-written guide.
Read `../../tests/test_stream_lifecycle.py` for stream and cancellation behavior.
Read `../../tests/test_tasks.py` for task admission and configuration changes.
