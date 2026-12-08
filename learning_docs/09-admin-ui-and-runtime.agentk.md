---
title: "How the admin UI reads and changes shared state"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/cli.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/runtime.py", "src/tokenjuggler/ui/server.py", "src/tokenjuggler/ui/static/index.html"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# How the admin UI reads and changes shared state

## Simple summary

The optional UI is a browser page served by a FastAPI application.
It can edit a local YAML file or publish central configuration. It also reads shared runtime and usage data.
Applications still call providers directly. The browser is not on the model request path.

## A concrete example

This invented local sequence opens the editor for the tutorial file:

```sh
uv run tokenjuggler --config demo.yaml ui --no-open
```

Open `http://127.0.0.1:8765` in a browser. For the already published tutorial namespace:

```sh
uv run tokenjuggler --central --namespace tutorial ui --no-open
```

Local Save and central Publish are different operations. Use the matching mode for the effect you need.

## The exact path

1. **Create the server.** `cmd_ui()` imports optional UI packages and constructs `create_app()` in file or central mode. Code: [src/tokenjuggler/cli.py:276](../src/tokenjuggler/cli.py#L276).
2. **Load metadata and YAML.** The browser reads `/api/meta` and `/api/config` to learn the source, enums, templates, and current version. Code: [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162).
3. **Validate edits.** `analyze()` uses the same Config and Registry checks as the library. It returns errors, routes, and whether named env vars are set. Code: [src/tokenjuggler/ui/server.py:103](../src/tokenjuggler/ui/server.py#L103).
4. **Save or publish.** `/api/save` validates and backs up a local file. `/api/push` validates and calls version-guarded central publishing. Code: [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162).
5. **Report application liveness.** `Runtime.start()` and heartbeat loops write expiring worker/call observations through the backend. Code: [src/tokenjuggler/runtime.py:45](../src/tokenjuggler/runtime.py#L45).
6. **Read runtime state.** `/api/runtime` reads calls/workers and project/task usage. The browser refreshes the Runtime tab every five seconds. Code: [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162).

## Diagram

```mermaid
flowchart TD
    n0["Create the server"]
    n1["Load metadata and YAML"]
    n0 --> n1
    n2["Validate edits"]
    n1 --> n2
    n3["Save or publish"]
    n2 --> n3
    n4["Report application liveness"]
    n3 --> n4
    n5["Read runtime state"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Browser to server to Redis

The static HTML owns edit state, forms, a YAML tab, and the Runtime display.
`GET /api/template/{name}` loads a packaged starter. `POST /api/parse` parses YAML text and analyzes it.
`POST /api/analyze` checks a raw object. These routes validate locally rather than testing live provider access.
`GET /api/docs` and `/api/docs/{slug}` expose the existing packaged human-written guides.
The new learning pages in this folder are standalone files; they are not added to that packaged UI guide list.

### Local Save versus central Publish

Local Save writes only the configured file and keeps its prior contents in a `.bak` file.
It preserves the YAML text supplied by the editor. Form edits are serialized as YAML and can lose comments.
Saving a file does not change objects already loaded by `from_config()` clients.
Central Publish calls `CentralConfig.push()` and can supply the editor's expected version.
A concurrent edit conflict returns HTTP 409. Invalid configuration returns HTTP 422.
The browser can explicitly reload the editor, replacing its draft with published configuration.

### Runtime observations

Workers send instance ID, project, loaded config version, and last-seen time.
Calls include call/instance ID, model, task/job IDs, start time, deployment, state, and version.
They refresh every ten seconds and become logically expired after thirty seconds without renewal.
The UI shows active/waiting groups and marks worker version mismatch as stale.
No Redis URL in a local-file UI means it cannot see another process's local backend.
Observation failures are logged without permitting quota bypass. A runtime API read failure becomes HTTP 503.
The dashboard is a liveness view, not a durable queue or authoritative completion log.

### Hosting boundary

The default bind is localhost, port 8765. The UI has no built-in login.
For shared hosting, put authentication and HTTPS in front of the Python server and keep Redis connectivity private.
The repository does not provide a deployed reverse proxy, cloud network, or production identity integration.


## What comes out

Analysis returns field errors and usable/unavailable routes, showing credential variable names and booleans rather than secret values.
Runtime returns namespace/version, active calls, waiting calls, workers, project usage, and task usage.

## Failure and edge cases

UI readiness reflects the UI process's environment, which may differ from application workers.
A current editor does not prove every worker has refreshed. A missing call observation does not prove the provider never received the call.
The UI cannot see local-only usage in another process. A static hosting service alone cannot execute its Redis publishing backend.

## Next

- [Run workers, diagnose failures, and recover state](10-operations-and-troubleshooting.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What is the UI responsible for?
2. **Easy.** What does a runtime observation describe?
3. **Medium.** What changes when you save local YAML?
4. **Medium.** Why can UI readiness differ from worker readiness?
5. **Hard.** Why is an expired observation not proof of zero provider work?
6. **Hard.** Why does shared UI hosting need an authentication layer?

<details>
<summary>Check your answers</summary>

1. **Easy.** Editing configuration and displaying shared runtime data. The FastAPI app manages configuration and reads runtime; apps call providers directly. [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162)

2. **Easy.** A live worker or call with identity and state. Runtime stores expiring liveness data rather than a durable job queue. [src/tokenjuggler/runtime.py:61](../src/tokenjuggler/runtime.py#L61)

3. **Medium.** The configured file and its backup are written. The save route writes files; loaded local clients do not watch them. [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162)

4. **Medium.** They may have different SDKs and credential environments. analyze constructs a registry in the UI server environment. [src/tokenjuggler/ui/server.py:103](../src/tokenjuggler/ui/server.py#L103)

5. **Hard.** Liveness reporting can stop independently of remote generation. Runtime writes are best-effort and separate from quota/provider work. [src/tokenjuggler/runtime.py:28](../src/tokenjuggler/runtime.py#L28)

6. **Hard.** The UI can change configuration but has no login. create_app exposes save/push routes with no built-in user authentication. [src/tokenjuggler/ui/server.py:162](../src/tokenjuggler/ui/server.py#L162)

</details>
