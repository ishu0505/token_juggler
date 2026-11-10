---
title: "Record usage, calculate cost, and export records"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/client.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/limiter/lua/settle.lua", "src/tokenjuggler/router.py", "src/tokenjuggler/tracking.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Record usage, calculate cost, and export records

## Simple summary

The tracker turns provider attempts into stored usage and cost totals.
Settlement writes rollup hashes and recent-call records in the same Redis script as quota correction.
The application can attach an `on_call` callback for its own storage or metrics.
This repository does not implement a durable external database connector.

## A concrete example

This invented application callback appends JSON records to a local file. It uses only the standard library.
It demonstrates an application-owned sink, not a production storage system.

```python
import asyncio
import json
from dataclasses import asdict
from pathlib import Path
from tokenjuggler import TokenJuggler

def append_record(record):
    with Path("tutorial-attempts.jsonl").open("a", encoding="utf-8") as target:
        target.write(json.dumps(asdict(record)) + "\n")

async def save_record(record):
    await asyncio.to_thread(append_record, record)

async def main():
    async with TokenJuggler.from_config("demo.yaml", on_call=save_record) as tj:
        await tj.generate("demo", "Name one planet.", max_output_tokens=32)
        print(await tj.usage())

if __name__ == "__main__":
    asyncio.run(main())
```

The same callback boundary can call your database client. Its schema, connection pool, retries, retention, and access rules belong to your application.

## The exact path

1. **Build one attempt record.** `Router._attempt()` creates a `CallRecord` for success or failure, with route and workload identity. Code: [src/tokenjuggler/router.py:182](../src/tokenjuggler/router.py#L182).
2. **Calculate configured cost.** `cost_usd()` uses input/output rates and the optional cached-input rate. Missing price yields None. Code: [src/tokenjuggler/tracking.py:41](../src/tokenjuggler/tracking.py#L41).
3. **Prepare usage writes.** `Tracker.usage_write()` creates project/task bucket keys, integer fields, index entries, and a recent-call stream entry. Code: [src/tokenjuggler/tracking.py:88](../src/tokenjuggler/tracking.py#L88).
4. **Commit with settlement.** `settle.lua` writes these fields together with quota adjustments and the settlement marker. Code: [src/tokenjuggler/limiter/lua/settle.lua:1](../src/tokenjuggler/limiter/lua/settle.lua#L1).
5. **Invoke the application sink.** `Router._emit()` invokes a sync or async callback after supported attempt paths settle. Callback errors are logged. Code: [src/tokenjuggler/router.py:280](../src/tokenjuggler/router.py#L280).
6. **Read aggregated usage.** `Tracker.usage()` finds indexed combinations, reads time buckets, totals fields, and computes average latency/overhead. Code: [src/tokenjuggler/tracking.py:122](../src/tokenjuggler/tracking.py#L122).

## Diagram

```mermaid
flowchart TD
    n0["Build one attempt record"]
    n1["Calculate configured cost"]
    n0 --> n1
    n2["Prepare usage writes"]
    n1 --> n2
    n3["Commit with settlement"]
    n2 --> n3
    n4["Invoke the application sink"]
    n3 --> n4
    n5["Read aggregated usage"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Record shape and units

`CallRecord` contains project, logical model, deployment, provider, outcome, usage, cost, provider latency, overhead, job/task IDs, estimated flag, error, and timestamp.
Usage contains input, output, reasoning, and cached input counts. Reasoning is already included in output.
Redis counters store money as integer micro-dollars. The public query converts the summed value back to dollars.
For an invented price of $2 per million input tokens and $8 per million output tokens, 100 input and 20 output tokens cost $0.00036 before any cache discount.
Unknown prices increment `unpriced`. A zero numeric subtotal with `unpriced > 0` is incomplete cost information, not proof that calls were free.

### Retention and query boundaries

Minute rollups last two hours; hour rollups last eight days; day rollups last ninety days in Redis.
`calls` uses approximate stream trimming around 100,000 entries. It is not an unlimited audit log.
`usage()` defaults to 24 hours of hourly buckets for the client's project. Use `all_projects=True` for all projects and `by_task=True` for task rows.
The oldest matching time bucket is included in full; a since time inside that bucket does not filter individual calls.
`recent_calls(50)` reads the namespace stream, not just the client's project. Apply application filtering if needed.
In-memory rollups do not apply Redis TTLs and disappear when the backend instance is discarded.

### External storage is a separate write

The callback runs after Redis settlement, outside its atomic operation. A callback failure cannot roll back provider work or Redis usage.
`_emit()` logs callback failures and lets the model call complete. No persistent retry queue or delivery acknowledgment is implemented here.
The unified cancellation/unexpected-error branch writes conservative Redis usage but does not call `_emit()` in the current code.
Therefore the callback must not be described as guaranteed delivery of every cleanup record.
The example file sink is suitable for inspecting the interface. Production durability and multiple-process file coordination are not supplied by it.


## What comes out

Usage rows include project/deployment identity, request and error totals, token totals, estimated/unpriced counts, cost, and average times.
Task queries add `task_id`. Recent-call entries flatten the usage fields into strings.

## Failure and edge cases

An expired bucket cannot supply old usage. Choose daily granularity for older retained totals, or maintain application-owned history.
One successful user answer can include several provider attempts. Requests in a rollup count attempts, not unique successful user jobs.
Neither a returned model response nor a completed Redis settlement proves your external sink stored a record.

## Next

- [How the admin UI reads and changes shared state](09-admin-ui-and-runtime.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What do usage rollups summarize?
2. **Easy.** Where can long-term custom history go?
3. **Medium.** What does missing configured price mean?
4. **Medium.** Why can a since query include slightly older usage?
5. **Hard.** Why is on_call not an exactly-once external transaction?
6. **Hard.** Why should recent_calls be filtered before a project-specific view?

<details>
<summary>Check your answers</summary>

1. **Easy.** Provider attempt counts, tokens, cost, and timing. Tracker fields summarize attempts by project/deployment/time. [src/tokenjuggler/tracking.py:88](../src/tokenjuggler/tracking.py#L88)

2. **Easy.** An application-owned sink attached through on_call. The callback is the extension point; no external SQL connector is supplied. [src/tokenjuggler/router.py:280](../src/tokenjuggler/router.py#L280)

3. **Medium.** Cost is unknown and tracked as unpriced. Unknown price is None per call and an unpriced count in rollups. [src/tokenjuggler/tracking.py:41](../src/tokenjuggler/tracking.py#L41)

4. **Medium.** It includes the whole oldest selected time bucket. Bucket sums cannot remove individual events within the first bucket. [src/tokenjuggler/tracking.py:122](../src/tokenjuggler/tracking.py#L122)

5. **Hard.** It runs outside Redis settlement without durable delivery retries. Atomic settlement does not extend across an arbitrary callback; some cleanup branches also omit it. [src/tokenjuggler/router.py:280](../src/tokenjuggler/router.py#L280)

6. **Hard.** The underlying stream is shared across the namespace. Tracker reads one namespace-wide calls stream. [src/tokenjuggler/tracking.py:175](../src/tokenjuggler/tracking.py#L175)

</details>
