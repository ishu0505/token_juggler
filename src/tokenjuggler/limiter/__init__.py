"""Quota enforcement: turns deployments + a call's cost into bucket reservations.

Each deployment's quota is checked at up to three scopes, all-or-nothing:

* the deployment itself (`gpt-5.4@openai`),
* its account, when the account has account-wide limits,
* the calling project's slice, when the project has a `share`.

A call reserves its cost on every bucket of every scope in one atomic step,
and settles afterwards: the difference between reserved and actual usage is
refunded (or charged). Keys all carry a `{namespace}` hash tag so a whole
namespace lives in one Redis Cluster slot.
"""

from __future__ import annotations

import asyncio
import random
import uuid
from collections.abc import Awaitable, Callable
from dataclasses import dataclass, field
from urllib.parse import quote

from tokenjuggler.limiter.backend import (
    AcquireResult,
    Adjustment,
    Backend,
    BucketSpec,
    CandidateSpec,
    InProcessBackend,
    RedisBackend,
    UsageWrite,
    lease_ms_for,
)
from tokenjuggler.registry import Deployment, Registry
from tokenjuggler.settings import LIMIT_KINDS, Limits, Strategy, Window
from tokenjuggler.utils.logger import get_logger

log = get_logger("tokenjuggler.limiter")

__all__ = [
    "AcquireResult", "Backend", "Cost", "Hold", "InProcessBackend", "Limiter",
    "RedisBackend", "UsageWrite",
]


@dataclass(frozen=True)
class Cost:
    """What one call spends against quotas. Output is whatever was reserved:
    max_output_tokens under strict reservation, an estimate otherwise."""

    input_tokens: int
    output_tokens: int

    def units(self, kind: str) -> int:
        match kind:
            case "requests":
                return 1
            case "input":
                return self.input_tokens
            case "output":
                return self.output_tokens
            case "total":
                return self.input_tokens + self.output_tokens
        raise ValueError(kind)


@dataclass
class Hold:
    """Quota held for one call on one deployment, until `Limiter.settle`."""

    deployment: Deployment
    request_id: str
    cost: Cost
    buckets: tuple[tuple[BucketSpec, str], ...]  # (bucket, kind)
    concurrency_key: str | None
    settled: bool = field(default=False, repr=False)
    concurrency_keys: tuple[str, ...] = ()
    task_id: str | None = None
    job_id: str | None = None
    heartbeat: asyncio.Task | None = field(default=None, repr=False)
    settle_lock: asyncio.Lock = field(default_factory=asyncio.Lock, repr=False)
    owner: asyncio.Task | None = field(default=None, repr=False)
    on_lease_error: Callable[[], Awaitable[None]] | None = field(default=None, repr=False)
    lease_cleanup: asyncio.Task | None = field(default=None, repr=False)


class ConfigChanged(RuntimeError):
    """The central version changed before admission; reload and plan again."""


class Limiter:
    def __init__(self, registry: Registry, backend: Backend, *, project: str | None = None,
                 config_version: int | None = None):
        self.registry = registry
        self.backend = backend
        self.project = project
        self.config_version = config_version
        cfg = registry.config
        self._ns = cfg.namespace
        self._headroom = cfg.defaults.headroom
        self._lease_ms = lease_ms_for(cfg.defaults.request_timeout_seconds)

    # -- keys -----------------------------------------------------------------

    def key(self, *parts: str) -> str:
        return ":".join([f"{{{self._ns}}}", *parts])

    def cooldown_key(self, dep: Deployment) -> str:
        return self.key("cool", dep.id)

    # -- planning -------------------------------------------------------------

    def _scope_buckets(
        self, scope: str, label: str, limits: Limits, share: float, cost: Cost,
        window: Window,
    ) -> list[tuple[BucketSpec, str]]:
        # Sliding: a burst of C/2 plus C/2 of refill per window can never put
        # more than C into any rolling window.
        factor = 0.5 if window is Window.SLIDING else 1.0
        out = []
        for name, value in limits.buckets().items():
            window_s, kind = LIMIT_KINDS[name]
            capacity = value * share * self._headroom * factor
            window_ms = window_s * 1000
            per_unit = window_ms / capacity
            out.append((
                BucketSpec(
                    key=self.key("b", scope, name),
                    per_unit_ms=per_unit,
                    units=cost.units(kind),
                    # The burst allowance. At least one unit, so a fractional
                    # capacity (rpm 1 x headroom 0.95, a 0.3 share of rpm 2)
                    # still admits one request, then enforces the rate.
                    # (+1 ms absorbs float rounding at epoch-ms magnitudes.)
                    window_ms=window_ms if per_unit < window_ms else per_unit + 1,
                    label=f"{label} {name}",
                ),
                kind,
            ))
        return out

    def task_policy(self, task_id: str | None):
        project = self.registry.config.projects.get(self.project)
        if task_id is None:
            return project, None
        if project is None or task_id not in project.tasks:
            raise ValueError(f"unknown task {task_id!r} for project {self.project!r}")
        task = project.tasks[task_id]
        if not task.enabled:
            raise ValueError(f"task {task_id!r} is paused")
        return project, task

    def _task_plan(self, dep, cost, task_id):
        project, task = self.task_policy(task_id)
        window = self.registry.config.defaults.window
        required, pools, checks, conc_pools = [], [], [], []
        if project is None:
            return required, pools, checks, conc_pools
        scope = f"project:{quote(self.project, safe='')}"
        required += self._scope_buckets(scope, f"project {self.project}", project.limits,
                                        1, cost, window)
        if project.limits.max_concurrent:
            checks.append((self.key("conc", scope), project.limits.max_concurrent))
        if task:
            required += self._scope_buckets(f"{scope}:task:{task_id}", f"task {task_id}",
                                            task.limits, 1, cost, window)
            if task.limits.max_concurrent:
                checks.append((self.key("conc", scope, "task", task_id), task.limits.max_concurrent))
        for kind in [*LIMIT_KINDS, "max_concurrent"]:
            owners = {name: policy for name, policy in project.tasks.items()
                      if policy.enabled and getattr(policy.reserve, kind)}
            if not owners:
                continue
            total = getattr(project.limits, kind)
            options = []
            if task_id in owners:
                options.append((f"reserve:{task_id}", getattr(owners[task_id].reserve, kind)))
            unreserved = total - sum(getattr(p.reserve, kind) for p in owners.values())
            if unreserved:
                options.append(("pool", unreserved))
            options += [(f"reserve:{name}", getattr(p.reserve, kind))
                        for name, p in sorted(owners.items()) if name != task_id and p.lend_idle]
            if kind == "max_concurrent":
                conc_pools.append(tuple((self.key("conc", scope, source), value)
                                        for source, value in options))
            else:
                pool = []
                for source, value in options:
                    limits = Limits.model_validate({kind: value})
                    pool += self._scope_buckets(f"{scope}:{source}", f"task allocation {source}",
                                                limits, 1, cost, window)
                pools.append(tuple(pool))
        return required, pools, checks, conc_pools

    def plan(self, dep: Deployment, cost: Cost, task_id: str | None = None) -> tuple[CandidateSpec, tuple]:
        buckets = self._scope_buckets(f"d:{dep.id}", dep.id, dep.limits, 1.0, cost, dep.window)
        if dep.account_limits:
            buckets += self._scope_buckets(
                f"a:{dep.account}", f"account {dep.account}", dep.account_limits, 1.0, cost,
                dep.window,
            )
        quota = self.registry.project_quota(self.project, dep.id)
        if quota and quota.cap:
            buckets += self._scope_buckets(
                f"p:{self.project}:{dep.id}", f"project {self.project} cap on {dep.id}",
                dep.limits, quota.cap, cost, dep.window,
            )
        sources = self._sources(dep, cost)
        task_buckets, pools, checks, conc_pools = self._task_plan(dep, cost, task_id)
        buckets += task_buckets
        if dep.account_limits and dep.account_limits.max_concurrent:
            checks.append((self.key("conc", "account", dep.account), dep.account_limits.max_concurrent))
        concurrency = None
        if dep.limits.max_concurrent:
            concurrency = (self.key("conc", dep.id), dep.limits.max_concurrent)
        spec = CandidateSpec(
            deployment_id=dep.id,
            cooldown_key=self.cooldown_key(dep),
            buckets=tuple(b for b, _ in buckets),
            concurrency=concurrency,
            sources=tuple(tuple(b for b, _ in group) for group in sources),
            sources_required=bool(self.registry.reservations(dep.id)),
            quota_pools=tuple(tuple(b for b, _ in pool) for pool in pools),
            concurrency_checks=tuple(checks),
            concurrency_pools=tuple(conc_pools),
        )
        return spec, (tuple(buckets), tuple(tuple(g) for g in sources), pools)

    def _sources(self, dep: Deployment, cost: Cost) -> list[list[tuple[BucketSpec, str]]]:
        """Where a call's quota comes from when projects hold reservations.

        The deployment's quota is split into each reserving project's slice
        plus a shared pool of whatever is unreserved. A call draws, in order,
        from its own project's reserve, then the shared pool, then any reserve
        whose owner lends it while idle. With no reservations on the
        deployment there are no sources and nothing changes.
        """
        reservations = self.registry.reservations(dep.id)
        if not reservations:
            return []

        def slice_of(scope: str, label: str, fraction: float):
            return self._scope_buckets(scope, label, dep.limits, fraction, cost, dep.window)

        groups = []
        own = reservations.get(self.project) if self.project else None
        if own:
            groups.append(slice_of(f"r:{self.project}:{dep.id}",
                                   f"project {self.project} reserve on {dep.id}", own.reserve))
        pool = 1 - sum(q.reserve for q in reservations.values())
        if pool > 1e-9:
            groups.append(slice_of(f"pool:{dep.id}", f"shared pool on {dep.id}", pool))
        for name in sorted(reservations):
            quota = reservations[name]
            if name != self.project and quota.lend_idle:
                groups.append(slice_of(f"r:{name}:{dep.id}",
                                       f"project {name} reserve (lent) on {dep.id}", quota.reserve))
        return groups

    # -- the two calls every model call makes ---------------------------------

    async def acquire(
        self,
        deployments: list[Deployment],
        costs: list[Cost],
        *,
        strategy: Strategy = Strategy.PRIORITY,
        rr_scope: str = "",
        task_id: str | None = None,
        job_id: str | None = None,
    ) -> tuple[Hold | None, AcquireResult]:
        """Reserve quota on the best candidate that has room, or on none."""
        order = list(range(len(deployments)))
        if strategy is Strategy.WEIGHTED:
            order = _weighted_order([d.weight for d in deployments])
        planned = [self.plan(deployments[i], costs[i], task_id) for i in order]
        request_id = uuid.uuid4().hex
        result = await self.backend.acquire(
            [spec for spec, _ in planned],
            mode="least" if strategy is Strategy.LEAST_USED else "first",
            rr_key=self.key("rr", rr_scope) if strategy is Strategy.ROUND_ROBIN else None,
            member=request_id,
            lease_ms=self._lease_ms,
            version_key=self.key("config") if self.config_version is not None else None,
            version=self.config_version,
        )
        if result.stale:
            raise ConfigChanged("central configuration changed")
        if result.index is None:
            return None, result
        winner = order[result.index]
        spec, (required, sources, pools) = planned[result.index]
        # The hold owns the required buckets plus the source that paid, so the
        # settle refunds exactly where the reservation was taken.
        paid = sources[result.source] if result.source is not None else ()
        paid += tuple(pool[i] for pool, i in zip(pools, result.pool_sources))
        concurrency_keys = tuple(k for k, _ in spec.concurrency_checks)
        concurrency_keys += tuple(pool[i][0] for pool, i in
                                  zip(spec.concurrency_pools, result.concurrency_sources))
        if spec.concurrency:
            concurrency_keys += (spec.concurrency[0],)
        hold = Hold(
            deployment=deployments[winner],
            request_id=request_id,
            cost=costs[winner],
            buckets=required + paid,
            concurrency_key=spec.concurrency[0] if spec.concurrency else None,
            concurrency_keys=concurrency_keys, task_id=task_id, job_id=job_id,
            owner=asyncio.current_task(),
        )
        if concurrency_keys:
            hold.heartbeat = asyncio.create_task(self._renew_loop(hold))
        return hold, result

    async def _renew_loop(self, hold):
        while True:
            await asyncio.sleep(self._lease_ms / 3000)
            try:
                renewed = await asyncio.wait_for(
                    self.backend.renew(hold.concurrency_keys, hold.request_id, self._lease_ms),
                    timeout=min(10, self._lease_ms / 6000),
                )
            except Exception:  # noqa: BLE001 - fail closed on any lease renewal failure
                renewed = False
            if not renewed:
                log.error("concurrency lease lost; stopping the held call")
                if hold.on_lease_error:
                    hold.lease_cleanup = asyncio.create_task(hold.on_lease_error())
                elif hold.owner:
                    hold.owner.cancel()
                return

    async def settle(
        self,
        hold: Hold,
        *,
        actual: Cost | None,
        sent: bool = True,
        usage: UsageWrite | None = None,
    ) -> None:
        """Correct the reservation to what the call really cost.

        `actual=None` means the call failed. If it never left this process,
        everything is refunded. If it reached the provider, the request and
        its input tokens stay counted - providers count rejected and failed
        requests too - and only the unproduced output is refunded.
        """
        async with hold.settle_lock:
            if hold.settled:
                return
            # Stop renewal before release, avoiding a race with missing leases.
            if hold.heartbeat:
                hold.heartbeat.cancel()
                await asyncio.gather(hold.heartbeat, return_exceptions=True)
            await self._settle(hold, actual=actual, sent=sent, usage=usage)
            hold.settled = True

    async def _settle(self, hold, *, actual, sent, usage):
        if actual is None:
            actual = (
                Cost(hold.cost.input_tokens, 0) if sent else Cost(0, 0)
            )
            keep_request = sent
        else:
            keep_request = True
        adjustments = []
        for bucket, kind in hold.buckets:
            if kind == "requests":
                delta = 0 if keep_request else -1
            else:
                delta = actual.units(kind) - hold.cost.units(kind)
            if delta:
                adjustments.append(Adjustment(bucket.key, bucket.per_unit_ms, delta))
        await self.backend.settle(
            adjustments,
            concurrency=None,
            concurrency_keys=hold.concurrency_keys, member=hold.request_id,
            settlement_key=self.key("settled", hold.request_id),
            usage=usage,
        )

    async def cooldown(self, dep: Deployment, seconds: float) -> None:
        await self.backend.cooldown(self.cooldown_key(dep), int(seconds * 1000))


def _weighted_order(weights: list[int]) -> list[int]:
    """A random order where heavier candidates tend to come first."""
    remaining = [i for i, w in enumerate(weights) if w > 0]
    order: list[int] = []
    while remaining:
        pick = random.choices(remaining, weights=[weights[i] for i in remaining])[0]
        order.append(pick)
        remaining.remove(pick)
    # Zero-weight candidates are last resorts, not excluded.
    return order + [i for i, w in enumerate(weights) if w == 0]
