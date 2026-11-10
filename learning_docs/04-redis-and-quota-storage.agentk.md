---
title: "How Redis stores and protects shared quota"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/central.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/limiter/backend.py", "src/tokenjuggler/limiter/lua/acquire.lua", "src/tokenjuggler/limiter/lua/observe.lua", "src/tokenjuggler/limiter/lua/renew.lua", "src/tokenjuggler/limiter/lua/settle.lua", "src/tokenjuggler/runtime.py", "src/tokenjuggler/tracking.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# How Redis stores and protects shared quota

## Simple summary

Redis is the shared state store. It holds quota debt, concurrency leases, configuration, usage, and runtime observations.
There is no built-in SQL database or ORM. Lua scripts run the accounting operations inside Redis.
The Python backend prepares script arguments; the limiter remembers which buckets paid for each hold.

## A concrete example

This invented example uses namespace `tutorial`, model `demo`, and account `primary`.
A request reserves 100 input tokens and 32 output tokens. The provider later reports 80 input and 12 output tokens.
Settlement refunds 20 input and 20 output units to the buckets that paid. The request count remains charged.
A hold is the in-memory record that connects this reservation to its later settlement.

## The exact path

1. **Build all quota scopes.** `Limiter.plan()` builds deployment, account, project, task, reserve-pool, and concurrency checks. Code: [src/tokenjuggler/limiter/__init__.py:196](../src/tokenjuggler/limiter/__init__.py#L196).
2. **Encode keys and arguments.** `RedisBackend.acquire()` collects key indexes and encodes candidate plans as JSON for Lua. Code: [src/tokenjuggler/limiter/backend.py:156](../src/tokenjuggler/limiter/backend.py#L156).
3. **Select and reserve.** `acquire.lua` verifies the central version, checks availability, and commits one winning plan. Other callers cannot interleave commands within this script. Code: [src/tokenjuggler/limiter/lua/acquire.lua:1](../src/tokenjuggler/limiter/lua/acquire.lua#L1).
4. **Keep concurrency alive.** `renew.lua` extends only existing, unexpired ownership. A missing lease cannot be resurrected. Code: [src/tokenjuggler/limiter/lua/renew.lua:1](../src/tokenjuggler/limiter/lua/renew.lua#L1).
5. **Correct accounting once.** `Limiter._settle()` calculates actual-minus-reserved adjustments and supplies every held concurrency key. Code: [src/tokenjuggler/limiter/__init__.py:359](../src/tokenjuggler/limiter/__init__.py#L359).
6. **Store settlement and usage together.** `settle.lua` adjusts debt, removes leases, writes usage, and stores a one-hour settlement marker. Code: [src/tokenjuggler/limiter/lua/settle.lua:1](../src/tokenjuggler/limiter/lua/settle.lua#L1).

## Diagram

```mermaid
flowchart TD
    n0["Build all quota scopes"]
    n1["Encode keys and arguments"]
    n0 --> n1
    n2["Select and reserve"]
    n1 --> n2
    n3["Keep concurrency alive"]
    n2 --> n3
    n4["Correct accounting once"]
    n3 --> n4
    n5["Store settlement and usage together"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Key families and their owners

All keys start with `{namespace}`. The braces are a Redis hash tag: they keep related keys in the same hash slot.
That naming rule does not make the default Redis client cluster-aware.

- `{tutorial}:b:d:demo@primary:rpm`: string containing a theoretical arrival time in milliseconds. `acquire.lua` writes the reservation; `settle.lua` adjusts it.
- A bucket's `:rate` companion: string containing milliseconds per quota unit. Admission and settlement use it to preserve debt when rates change.
- `{tutorial}:b:a:primary:<kind>`: additional account-wide rate debt. Project/task and reserve/pool scopes have their own `b:` keys.
- `{tutorial}:conc:demo@primary`: sorted set of request IDs, scored by lease expiry. Admission adds members; renewal extends them; settlement removes them.
- Account, project, task, and reserve concurrency keys: more sorted sets checked and held for the same attempt. One call may hold several.
- `{tutorial}:cool:demo@primary`: expiring cooldown string. `Limiter.cooldown()` writes it; admission checks its remaining lifetime.
- `{tutorial}:rr:<model>`: round-robin counter, retained for one day after use.
- `{tutorial}:settled:<request_id>`: one-hour duplicate-settlement marker. It protects refunds and usage from repeated cleanup.
- `{tutorial}:config`: hash of version, YAML, SHA-256, update time, and author. `CentralConfig` writes it; clients and the UI read it.
- `{tutorial}:config:history`: newest-first list, capped at 20 published entries. Rollback reads an old entry and publishes it as a new version.
- `{tutorial}:u:<project>:<deployment>:<granularity>:<bucket>`: integer rollup hash. `{tutorial}:ut:...` adds task-level rollups.
- `{tutorial}:u:idx` and `{tutorial}:ut:idx`: sets indexing known usage combinations. Usage reads these instead of scanning all Redis keys.
- `{tutorial}:calls`: approximately capped recent-call stream. Settlement writes attempt fields; `recent_calls()` reads newest first.
- `{tutorial}:runtime:calls` and `:workers`: sorted-set expiry indexes with companion `:data` hashes of JSON observations. Runtime writes them; the UI reads them.

These relationships are application conventions, not SQL foreign keys. Configuration names a deployment; that identity appears in quota keys and usage records.
One configured deployment can have many holds, many time-bucket hashes, and many attempt records.
Exact key builders: [src/tokenjuggler/limiter/__init__.py:106](../src/tokenjuggler/limiter/__init__.py#L106), [src/tokenjuggler/tracking.py:88](../src/tokenjuggler/tracking.py#L88), [src/tokenjuggler/central.py:48](../src/tokenjuggler/central.py#L48), [src/tokenjuggler/limiter/backend.py:243](../src/tokenjuggler/limiter/backend.py#L243).

### How continuous refill works

The backend stores time debt rather than decrementing a counter every second.
For a positive rate capacity, `per_unit_ms = window_ms / capacity`. Each admitted unit moves the theoretical arrival time forward.
Elapsed time lets that debt drain. Admission checks whether the proposed time fits the burst allowance.
This is Generic Cell Rate Algorithm (GCRA) arithmetic. `headroom` reduces usable capacity.
`token_bucket` permits a full burst plus continuous refill. `sliding` halves the burst/refill capacity, trading throughput for a stricter rolling-window bound.
Very small fractional request capacity still permits one request and then enforces its slower refill rate.

### Expiry and atomicity boundaries

Rate keys expire after their calculated debt/burst horizon plus a margin. Concurrency members carry individual expiry times.
Lease duration is provider timeout plus 30 seconds; renewal runs at about one third of that lease interval.
Runtime observation liveness is 30 seconds, refreshed every 10 seconds. The physical observation keys have a longer expiry margin.
Usage retention is two hours for minute buckets, eight days for hour buckets, and ninety days for day buckets.
Usage index sets and the current central config have no automatic expiry in these writers.
Acquire and settle are separate atomic scripts. A provider HTTPS call sits between them and cannot be part of a Redis transaction.
Do not interpret all-or-nothing admission as zero Redis writes on denial: candidate checks can update rate metadata and remove expired members without reserving new capacity.

### In-memory equivalent

`InProcessBackend` uses a lock and Python dictionaries for matching admission and settlement arithmetic.
It implements lease expiry, runtime expiry, and one-hour settlement deduplication.
Its rollup hashes ignore Redis TTLs and live for the backend lifetime. It does not provide Redis's cross-process sharing or central version storage.
See [src/tokenjuggler/limiter/backend.py:421](../src/tokenjuggler/limiter/backend.py#L421).


## What comes out

Admission returns a `Hold` or an `AcquireResult` with reasons and a possible wait.
Settlement changes stored accounting and usage. Neither operation stores the prompt or file payload as quota data.

## Failure and edge cases

A Redis failure does not authorize a provider call without admission. There is no automatic fallback from a failing shared backend to independent local counters.
A dead worker stops renewing; leases eventually expire. That cannot recover exact unknown provider token usage.
Deleting Redis state loses quota debt and may allow overspend. Losing central configuration also prevents new central clients from loading it.
The one-hour marker is bounded duplicate protection, not indefinite exactly-once processing.

## Next

- [Publish configuration and follow live changes](05-central-configuration-flow.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What does Redis store for quota enforcement?
2. **Easy.** What does a hold connect?
3. **Medium.** Why select a route inside the admission script?
4. **Medium.** A call reserved 32 output tokens and used 12. What settles?
5. **Hard.** What does a settlement marker protect against?
6. **Hard.** Why do namespace hash tags not prove cluster support?

<details>
<summary>Check your answers</summary>

1. **Easy.** Shared rate debt and active concurrency ownership. Quota keys hold accounting and leases, not model payloads. [src/tokenjuggler/limiter/__init__.py:196](../src/tokenjuggler/limiter/__init__.py#L196)

2. **Easy.** A reservation to its later settlement. A Hold remembers paid buckets, costs, and concurrency keys. [src/tokenjuggler/limiter/__init__.py:69](../src/tokenjuggler/limiter/__init__.py#L69)

3. **Medium.** Selection and reservation must see one shared state. Separate reads and writes would let callers race for the same room. [src/tokenjuggler/limiter/backend.py:156](../src/tokenjuggler/limiter/backend.py#L156)

4. **Medium.** A refund of 20 output units to the paying buckets. Actual-minus-reserved is negative twenty; the request was still sent. [src/tokenjuggler/limiter/__init__.py:359](../src/tokenjuggler/limiter/__init__.py#L359)

5. **Hard.** Repeated cleanup refunding and recording the same hold. The marker guards settlement replay for one hour, not provider deduplication. [src/tokenjuggler/limiter/lua/settle.lua:1](../src/tokenjuggler/limiter/lua/settle.lua#L1)

6. **Hard.** The default connection still lacks cluster redirect handling. Key colocation and cluster-aware client behavior are different requirements. [src/tokenjuggler/limiter/backend.py:151](../src/tokenjuggler/limiter/backend.py#L151)

</details>
