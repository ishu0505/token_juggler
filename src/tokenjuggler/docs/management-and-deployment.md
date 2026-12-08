# Central management, task budgets and cloud deployment

TokenJuggler remains a **Python package with an optional admin web service**.
Applications call providers directly. Redis holds shared quota, configuration,
usage rollups and expiring runtime observations. No provider gateway is required.

## What works today

| Capability | Support |
|---|---|
| Edit local YAML in a browser | `tokenjuggler ui` |
| Edit and publish central configuration | `tokenjuggler --central ui` |
| Live central changes without restart | New and waiting calls check the current version before admission |
| Project quota allocation | Deployment percentage caps/reserves, plus absolute project budgets |
| Task budgets | Independent request/token limits and concurrency across all routes and replicas |
| Dedicated task capacity | Optional absolute reserves with optional lending |
| Runtime dashboard | Active/waiting calls, worker versions and project/task usage |
| Native streaming concurrency | Slot held until exhaustion, close, error or cancellation |

## Start the management UI

```bash
# Install tokenjuggler[ui] and set REDIS_URL.
tokenjuggler config push tokenjuggler.yaml
tokenjuggler --central --namespace tj ui --no-open
```

Open http://127.0.0.1:8765. **Projects** edits deployment fractions and absolute
project budgets. **Tasks** edits workload ceilings, reserves, lending and pause.
**Publish to Redis** validates the whole config and checks the version you edited,
so another editor's newer publication cannot be silently overwritten.

**Runtime** refreshes every five seconds and shows:

* Active provider attempts and calls waiting for admission, with project, task,
  job, model, deployment, duration and the call's configuration version.
* The published version, the editor's version, and each worker's loaded version.
  Reloading the editor is explicit and replaces unsaved edits.
* Project and task usage over the last 24 hours: attempts, errors, tokens and cost.
  Untagged calls appear only in project totals. Stream usage remains charged at
  the reservation and is marked as estimated; it is not parsed from SSE events.

Runtime observations contain IDs and state, **never prompts or provider keys**.
They renew every ten seconds and expire after thirty seconds without a heartbeat.
The dashboard is a view of live processes, not a durable job queue. Usage rollups
retain their existing minute/hour/day retention. Keep an `on_call` sink for
long-term records. Runtime observation failures are logged and do not bypass quota
checks. The in-memory backend cannot report another process's activity.

A local-file UI can show runtime activity when it and the applications use the same
Redis/namespace. Saving local YAML does not reload running `from_config()` clients.
For live management of **one project**, use central Redis configuration too.

For shared hosting, run the UI backend on a server/container with private Redis
connectivity. The UI has **no built-in login**; place it behind an authenticated
HTTPS proxy before exposing it. A static website alone cannot publish to Redis.

## Configure task budgets

Task IDs are reusable workload categories. `job_id` identifies an individual
execution and never creates a separate quota bucket. Task IDs use letters,
digits, underscores, dots and hyphens and must be configured for the client's
project. Unknown or paused tasks raise `ValueError` before calling a provider.

```yaml
projects:
  search-svc:
    # Absolute project totals across all deployments and fallback models.
    limits:
      rpm: 150
      tpm: 150000
      max_concurrent: 10
    tasks:
      interactive-search:
        limits: {rpm: 120, tpm: 100000, max_concurrent: 8}
        # Optional; omit when only ceilings are needed.
        reserve: {rpm: 60, tpm: 60000, max_concurrent: 6}
        lend_idle: false
      document-indexing:
        limits: {rpm: 30, tpm: 50000, max_concurrent: 3}
```

`limits` and `reserve` accept the usual limit kinds: `rps`, `rpm`, `rph`, `rpd`,
`input_tpm`, `output_tpm`, combined `tpm`, `tpd` and `max_concurrent`. Values are
nonnegative integers. Blank or zero means unlimited for ceilings and no allocation
for reserves. Set `enabled: false` to pause a task; **zero does not pause it**.

Rate limits use `defaults.window` and `defaults.headroom`; concurrency is an
integer count without headroom. Percentage project caps/reserves still apply
separately to each deployment. Each provider attempt reserves quota against all
applicable deployment, account, project and task scopes in one atomic operation.
Retries and failover attempts count against request budgets, so a task cannot
escape a cap by changing routes, models, job IDs or replicas. Calls without a task
ID still consume the project budget and can only use its unreserved/lent capacity.

A reserve requires a positive absolute project limit for the same kind. The sum
of enabled task reserves must fit that project limit, and each reserve must fit
its task ceiling when that ceiling is configured. The schema validates this on
local save and central publish. Rate capacity is selected independently for each
kind: own reserve first, then shared capacity, then another task's lent reserve.
Only the sources that paid are refunded when usage is reconciled. A request must
fit one source for each kind; it is not split across several rate allocations.
Size reserves/shared pools to accommodate the largest strictly reserved call.

**A cap is a ceiling; a reserve protects capacity within the project.** Outer
provider/account/deployment limits and other projects can still constrain calls.
A reserve cannot promise provider availability or model throughput. Increases
in configured quota do not increase a provider's actual quota.

Borrowing is optional. `lend_idle: true` lets other workloads consume the unused
reserve, but it cannot reclaim already running calls or already spent tokens.
Concurrency returns when borrowers finish; rate capacity refills over its window.
Disable lending for capacity that must remain available to its owner.

## Choose a task in application code

```python
import tokenjuggler as juggle

tj = await juggle.connect(project="search-svc")
task_id = "interactive-search" if is_interactive else "document-indexing"
r = await tj.generate(
    "gpt-5.6-terra", "Summarise this",
    task_id=task_id, job_id="execution-123", max_output_tokens=64,
)
rows = await tj.usage(by_task=True)
```

For native SDK clients or several calls in one workload, bind the identity in a
coroutine-local context:

```python
oai = tj.openai("gpt-5.6-terra")
with tj.task("interactive-search", job_id="execution-123"):
    await oai.responses.create(model="gpt-5.6-terra", input="hi", max_output_tokens=64)
    await tj.generate("gpt-5.6-terra", "hi", max_output_tokens=64)
```

The context belongs to this TokenJuggler instance, is inherited by child asyncio
tasks, and is reset on exit. Independent concurrent workloads do not overwrite
one another. Explicit `generate(task_id=..., job_id=...)` values override bound
values. The same context works with the Anthropic and Google Gen AI native clients.
Always exhaust streams or explicitly close them (prefer the SDK's stream context
manager), and call `await tj.aclose()` on shutdown.

## Live changes and outstanding work

Central clients poll every thirty seconds while idle. New generation calls also
check the published version. The atomic admission script refuses stale versions,
and waiting calls re-plan after refreshing (they poll at most about every 250 ms).
`refresh_seconds=0` disables **idle polling**, not admission-time version checks.
This avoids workers enforcing an older, more permissive limit after publication;
already admitted attempts finish with their original hold and configuration.
There is no simultaneous cutover of all running work.

* **Lower concurrency:** running calls are not cancelled. No new call is admitted
  until the existing leases fall below the new ceiling.
* **Lower RPM/TPM:** outstanding quota units are retained and converted to the new
  rate when the bucket is checked. A reduction can leave a bucket over budget;
  it must refill or receive settlement refunds before new calls fit.
* **Raise a limit:** use the additional capacity without clearing existing usage.
* **Settlement after a change:** the hold remembers which buckets paid. Refunds
  use the bucket's latest rate and settlement is idempotent for retry cleanup.
* **Pause/delete a task:** pending and new calls fail validation after refresh.
  Running attempts and streams finish and release their original leases.
* **Invalid configuration written directly to Redis:** the last valid local
  configuration remains loaded, but new admissions fail until valid config is
  published. Use the UI/CLI to preserve validation and version guarantees.

All concurrency scopes use expiring leases and renew while the attempt or stream
is held. Losing a lease or failing to renew it stops the local call or closes the
stream rather than continuing without a slot. Settlement releases every scope. Cancellation/error cleanup retains the
reservation when upstream usage is unknown, rather than incorrectly refunding
possibly consumed tokens. A dead worker's leases expire automatically. Clients
must share a Redis/namespace when they share actual provider quota; direct calls
outside the package are not accounted for. Mixing old package versions that lack
version checks with the new version cannot provide the same live-change guarantee.

## AWS, Azure and GCP compatibility

The architecture is portable to **AWS, Azure and GCP**: run Python 3.12+ on a VM,
container or Kubernetes service, with network access to provider endpoints and
shared Redis. This is an architectural compatibility assessment, not a claim
that this repository has been deployed and tested on every cloud service.

For managed Redis, select a configuration compatible with the current client:

| Cloud | Suitable starting configuration |
|---|---|
| AWS | ElastiCache Redis OSS with cluster mode disabled |
| Azure | Azure Managed Redis with the Non-clustered policy |
| GCP | Memorystore for Redis, rather than Redis Cluster |

Check the chosen service's scripting/command support, network access and auth/TLS
settings: [AWS commands](https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/SupportedCommands.html),
[Azure clustering policies](https://learn.microsoft.com/en-us/azure/redis/architecture),
[GCP supported commands](https://docs.cloud.google.com/memorystore/docs/redis/supported-commands).
Self-hosted Redis is also an option on each cloud.

**The default Redis connection is not cluster-aware.** Namespace hash tags keep
script keys in one slot, but do not make the default client follow cluster
redirects. Sharded Redis requires a cluster-aware client integration and validation
of scripts and central configuration operations. Rotating IAM/Entra credentials
also require credential refresh integration; the default connection takes a Redis
URL. See [`limiter/backend.py`](../limiter/backend.py).

Provide credentials through each application's environment, configure private
Redis connectivity and TLS, and protect the hosted admin UI. Serverless deployments
also need to account for request/stream timeouts and suspended background refresh
tasks. Hosting on a cloud does not automatically add support for every LLM service
that cloud offers; provider support remains the package's documented adapters.

## Would Go or Rust make it faster?

**Keep Python for now; profile before rewriting.** The request path waits on
provider HTTPS calls and Redis, and shared quota enforcement already executes
atomically in Redis Lua. There are no benchmarks here demonstrating that a
language rewrite would improve end-to-end latency.

Go or Rust can improve CPU-heavy work or memory use when profiling identifies a
bottleneck, but cannot remove provider latency or Redis round trips. First measure
routing/estimation overhead, reuse connections and keep Redis close to applications.

Keep the Python public API and native OpenAI, Google Gen AI and Anthropic SDK
integrations even if internals change. For a measured CPU bottleneck, a small Rust
extension is feasible through [PyO3](https://pyo3.rs/main/), with additional build
and wheel maintenance. Go is an option for a future standalone management service
or gateway; introducing a service adds networking and operational overhead.
Neither rewrite is justified solely to host the existing UI or add task policies.
