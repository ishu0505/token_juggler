---
title: "Publish configuration and follow live changes"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/central.py", "src/tokenjuggler/client.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/limiter/lua/acquire.lua"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Publish configuration and follow live changes

## Simple summary

Central configuration lets workers share one published YAML document in Redis.
An admin validates and publishes a version. Workers load it, check for changes, and rebuild their routing objects.
Admission verifies the version again inside Redis. Already admitted work keeps its original accounting context.

## A concrete example

This invented sequence uses `demo.yaml` from chapter 01 after enabling shared Redis.
Set `REDIS_URL` in the shell to the same reachable endpoint for the admin and workers.

```sh
uv run tokenjuggler --config demo.yaml check
uv run tokenjuggler config push demo.yaml --by tutorial-admin
uv run tokenjuggler --namespace tutorial config show
uv run tokenjuggler --namespace tutorial config history
uv run tokenjuggler --central --namespace tutorial --project tutorial-app check
```

In the application:

```python
tj = await TokenJuggler.connect(namespace="tutorial", project="tutorial-app")
try:
    result = await tj.generate("demo", "Name one planet.", max_output_tokens=32)
finally:
    await tj.aclose()
```

The push command takes its namespace from the YAML. Other central commands need the matching `--namespace`.

## The exact path

1. **Validate and fingerprint.** `CentralConfig.push()` parses YAML, checks its namespace, and computes its SHA-256. Code: [src/tokenjuggler/central.py:71](../src/tokenjuggler/central.py#L71).
2. **Publish atomically.** The embedded `_PUSH` Lua compares an optional expected version, increments version, writes the hash, and trims history. Code: [src/tokenjuggler/central.py:1](../src/tokenjuggler/central.py#L1).
3. **Connect a worker.** `TokenJuggler.connect()` fetches YAML, constructs the client, records version, and starts heartbeat/polling tasks. Code: [src/tokenjuggler/client.py:114](../src/tokenjuggler/client.py#L114).
4. **Reload changed configuration.** `reload_config()` fetches a changed version. `_apply_config()` builds registry, limiter, tracker, and router objects. Code: [src/tokenjuggler/client.py:157](../src/tokenjuggler/client.py#L157).
5. **Verify admission version.** The acquire script refuses mismatched versions before reserving a route. The client refreshes and retries admission. Code: [src/tokenjuggler/limiter/lua/acquire.lua:1](../src/tokenjuggler/limiter/lua/acquire.lua#L1).
6. **Keep the original hold.** An admitted attempt uses the limiter and hold that reserved its buckets, even when new calls use newer settings. Code: [src/tokenjuggler/limiter/__init__.py:359](../src/tokenjuggler/limiter/__init__.py#L359).

## Diagram

```mermaid
flowchart TD
    n0["Validate and fingerprint"]
    n1["Publish atomically"]
    n0 --> n1
    n2["Connect a worker"]
    n1 --> n2
    n3["Reload changed configuration"]
    n2 --> n3
    n4["Verify admission version"]
    n3 --> n4
    n5["Keep the original hold"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Editing, conflict protection, and rollback

Use `config pull -o current.yaml` to save the published text. Edit it, inspect `config show`, and push with `--expect-version N`.
That option compares the version inside the publish script. A conflict raises `ConfigError`; pull the newer text and reapply your edit.
An identical YAML hash normally returns the existing version without republishing. It is not a new edit.
History retains the last 20 publications, including YAML. `config rollback N` republishes that old YAML as a new version.
It does not rewind quota counters or rewrite historical usage.

### What workers observe

Idle polling defaults to 30 seconds. `refresh_seconds=0` disables that background poll, but generation still reloads and admission still checks the version.
The client rebuilds its configuration-dependent objects together after parsing succeeds.
Waiting unified calls catch `ConfigChanged`, reload, validate the task again, and retry within the remaining wait budget.
Native generation has its own version-change retry loop. Old admitted attempts retain their snapshot.
Central state is shared; provider credentials remain in each worker's environment.

### Rate reductions and pauses

Admission converts outstanding time debt to the latest rate instead of starting an empty bucket.
An old hold's refund uses the latest stored per-unit rate. Lower concurrency leaves running attempts alone and blocks new ones until enough slots free.
Removing or pausing a task rejects new/waiting work after refresh; it does not cancel already admitted work.
A malformed publication written directly to Redis can leave the old configuration object loaded while preventing new admissions.
Use validated publication paths rather than editing the Redis hash by hand.


## What comes out

The published hash includes `version`, `yaml`, `sha256`, `updated_at`, and `updated_by`.
Workers expose their loaded version in runtime observations. A newer admin version does not mean every running call has switched configuration.

## Failure and edge cases

An empty namespace causes `connect()` to raise `ConfigError` with a publish instruction.
Wrong namespace or invalid YAML is refused through supported publishing APIs.
Polling errors are logged, but this does not guarantee that later generation can proceed with stale configuration.
The system has no simultaneous cutover of all in-flight work.

## Next

- [Share capacity between projects and tasks](06-projects-and-task-budgets.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What does central publishing share?
2. **Easy.** What does a central worker load at startup?
3. **Medium.** Why supply an expected version when publishing?
4. **Medium.** What does refresh_seconds=0 change?
5. **Hard.** What happens when a lower limit is published?
6. **Hard.** Why does rollback create a new version?

<details>
<summary>Check your answers</summary>

1. **Easy.** A validated configuration document and its version. CentralConfig stores YAML and metadata, not worker credentials or live objects. [src/tokenjuggler/central.py:71](../src/tokenjuggler/central.py#L71)

2. **Easy.** The published YAML for its chosen namespace. connect fetches one namespace and fails if it has no config. [src/tokenjuggler/client.py:114](../src/tokenjuggler/client.py#L114)

3. **Medium.** To detect a newer edit before overwriting its configuration. The Lua compare-and-set prevents concurrent edit loss; it does not reset quota. [src/tokenjuggler/central.py:71](../src/tokenjuggler/central.py#L71)

4. **Medium.** It disables idle polling but keeps generation version checks. Generation reloads and atomic admission checks remain active. [src/tokenjuggler/client.py:203](../src/tokenjuggler/client.py#L203)

5. **Hard.** Existing debt remains and new admission uses the lower rate. Rate metadata preserves outstanding units across the change. [src/tokenjuggler/limiter/lua/acquire.lua:1](../src/tokenjuggler/limiter/lua/acquire.lua#L1)

6. **Hard.** It republishes old settings without rewinding accounting history. Rollback calls push with an old YAML body; quota and usage are separate state. [src/tokenjuggler/central.py:109](../src/tokenjuggler/central.py#L109)

</details>
