"""Where bucket state lives: Redis (shared) or this process (single worker).

Both backends implement the same GCRA arithmetic - the Redis one in Lua (see
`lua/acquire.lua` for the algorithm), the in-process one in Python - and the
test suite runs every limiter test against both.
"""

from __future__ import annotations

import json
import math
import threading
import time
from collections import defaultdict, deque
from dataclasses import dataclass
from importlib import resources
from typing import Any, Literal, Protocol


@dataclass(frozen=True)
class BucketSpec:
    key: str
    per_unit_ms: float  # window / capacity
    units: float  # what this call spends
    window_ms: int
    label: str  # e.g. "gpt-5.4@openai output_tpm", for error messages


@dataclass(frozen=True)
class CandidateSpec:
    deployment_id: str
    cooldown_key: str
    buckets: tuple[BucketSpec, ...]  # all must have room
    concurrency: tuple[str, int] | None = None  # (key, max in flight)
    # Alternative quota sources, tried in order; the first with room pays.
    # Used for project reservations: own reserve, shared pool, lent reserves.
    sources: tuple[tuple[BucketSpec, ...], ...] = ()
    # True when the deployment has reservations, so a call MUST be paid from
    # a source - and having none at all means everything is reserved for others.
    sources_required: bool = False
    quota_pools: tuple[tuple[BucketSpec, ...], ...] = ()
    concurrency_checks: tuple[tuple[str, int], ...] = ()
    concurrency_pools: tuple[tuple[tuple[str, int], ...], ...] = ()


@dataclass(frozen=True)
class AcquireResult:
    index: int | None  # position in the candidate list that won, 0-based
    source: int | None = None  # which of the winner's sources paid, 0-based
    # When nothing fit: ms until something might. None means nothing ever
    # will - the request is bigger than every candidate's whole quota.
    wait_ms: float | None = None
    reasons: tuple[str, ...] = ()
    pool_sources: tuple[int, ...] = ()
    concurrency_sources: tuple[int, ...] = ()
    stale: bool = False


@dataclass(frozen=True)
class Adjustment:
    key: str
    per_unit_ms: float
    delta_units: float  # actual - reserved; negative is a refund


@dataclass
class UsageWrite:
    rollup_keys: list[tuple[str, int]]  # (hash key, ttl ms)
    fields: dict[str, int]
    index: tuple[str, str] | None = None  # (set key, member)
    stream: tuple[str, int, dict[str, str]] | None = None  # (key, maxlen, entry)
    extra_indexes: tuple[tuple[str, str], ...] = ()


Mode = Literal["first", "least"]


class Backend(Protocol):
    async def acquire(
        self, candidates: list[CandidateSpec], *, mode: Mode, rr_key: str | None,
        member: str, lease_ms: int, version_key: str | None = None, version: int | None = None,
    ) -> AcquireResult: ...

    async def settle(
        self, adjustments: list[Adjustment], *, concurrency: tuple[str, str] | None,
        usage: UsageWrite | None,
        concurrency_keys: tuple[str, ...] = (), member: str = "",
        settlement_key: str | None = None,
    ) -> None: ...

    async def renew(self, keys: tuple[str, ...], member: str, lease_ms: int) -> bool: ...

    async def observe(self, key: str, member: str, data: dict | None, ttl_ms: int = 30000) -> None: ...

    async def observations(self, key: str) -> list[dict]: ...

    async def cooldown(self, key: str, ms: int) -> None: ...

    async def read_hashes(self, keys: list[str]) -> list[dict[str, int]]: ...

    async def members(self, key: str) -> set[str]: ...

    async def recent(self, key: str, count: int) -> list[dict[str, str]]: ...

    async def close(self) -> None: ...


def _reason(raw: str, candidate: CandidateSpec) -> str:
    """Turn the script's 'full:2' into 'full: gpt-5.4@openai output_tpm'."""
    kind, _, index = raw.partition(":")
    if kind == "reserved":
        return f"reserved: all of {candidate.deployment_id} is reserved for other projects"
    if kind == "no_source":
        group, _, bucket = index.partition(":")
        label = candidate.sources[int(group) - 1][int(bucket) - 1].label
        return f"full: {label} (and every other quota source)"
    if index:
        return f"{kind}: {candidate.buckets[int(index) - 1].label}"
    return raw


class _KeyTable:
    """Collects KEYS for a script call, returning 1-based indexes (Lua style)."""

    def __init__(self) -> None:
        self.keys: list[str] = []
        self._index: dict[str, int] = {}

    def __call__(self, key: str) -> int:
        if key not in self._index:
            self.keys.append(key)
            self._index[key] = len(self.keys)
        return self._index[key]


def _lua(name: str) -> str:
    return resources.files("tokenjuggler.limiter").joinpath(f"lua/{name}").read_text()


class RedisBackend:
    """Shared state in Redis. Two round trips per call: acquire and settle."""

    def __init__(self, client: Any):
        self._redis = client
        self._acquire = client.register_script(_lua("acquire.lua"))
        self._settle = client.register_script(_lua("settle.lua"))
        self._renew = client.register_script(_lua("renew.lua"))
        self._observe = client.register_script(_lua("observe.lua"))

    @classmethod
    def from_url(cls, url: str, *, max_connections: int = 512) -> RedisBackend:
        import redis.asyncio as aioredis

        return cls(aioredis.from_url(url, decode_responses=True, max_connections=max_connections))

    async def acquire(self, candidates, *, mode, rr_key, member, lease_ms,
                      version_key=None, version=None):
        keys = _KeyTable()
        payload_cands = []
        for cand in candidates:
            entry: dict[str, Any] = {
                "cool": keys(cand.cooldown_key),
                "b": [[keys(b.key), b.per_unit_ms, b.units, b.window_ms, keys(b.key + ":rate")]
                      for b in cand.buckets],
            }
            if cand.sources_required:
                entry["sr"] = 1
            if cand.sources:
                entry["s"] = [
                    [[keys(b.key), b.per_unit_ms, b.units, b.window_ms, keys(b.key + ":rate")]
                     for b in group]
                    for group in cand.sources
                ]
            # Omitted rather than null: cjson decodes null to a truthy sentinel.
            if cand.concurrency:
                entry["conc"] = [keys(cand.concurrency[0]), cand.concurrency[1]]
            entry["qp"] = [
                [[keys(b.key), b.per_unit_ms, b.units, b.window_ms, keys(b.key + ":rate")]
                 for b in pool] for pool in cand.quota_pools
            ]
            entry["cc"] = [[keys(k), limit] for k, limit in cand.concurrency_checks]
            entry["cp"] = [[[keys(k), limit] for k, limit in pool]
                           for pool in cand.concurrency_pools]
            payload_cands.append(entry)
        payload = {
            "c": payload_cands, "mode": mode, "rr": keys(rr_key) if rr_key else 0,
            "m": member, "l": lease_ms,
            "vk": keys(version_key) if version_key else 0, "v": version or 0,
        }
        raw = json.loads(await self._acquire(keys=keys.keys, args=[json.dumps(payload)]))
        if raw.get("stale"):
            return AcquireResult(index=None, stale=True)
        if raw["ok"]:
            src = raw.get("src") or 0
            return AcquireResult(index=raw["ok"] - 1, source=src - 1 if src else None,
                                 pool_sources=tuple(i - 1 for i in raw.get("qp", [])),
                                 concurrency_sources=tuple(i - 1 for i in raw.get("cp", [])))
        why = raw.get("why") or []
        if isinstance(why, dict):  # cjson encodes an empty table as {}
            why = []
        wait = raw["wait"]
        return AcquireResult(
            index=None,
            wait_ms=None if wait < 0 else float(wait),
            reasons=tuple(_reason(r, c) for r, c in zip(why, candidates)),
        )

    async def settle(self, adjustments, *, concurrency, usage, concurrency_keys=(), member="",
                     settlement_key=None):
        keys = _KeyTable()
        payload: dict[str, Any] = {
            "a": [[keys(a.key), a.per_unit_ms, a.delta_units, keys(a.key + ":rate")]
                  for a in adjustments if a.delta_units],
            "cs": [[keys(k), member] for k in concurrency_keys],
            "done": keys(settlement_key) if settlement_key else 0,
        }
        if concurrency:
            payload["cc"] = [keys(concurrency[0]), concurrency[1]]
        if usage:
            payload["u"] = {
                "k": [keys(k) for k, _ in usage.rollup_keys],
                "ttl": [ttl for _, ttl in usage.rollup_keys],
                "f": usage.fields,
            }
            if usage.index:
                payload["ix"] = [keys(usage.index[0]), usage.index[1]]
            payload["ixs"] = [[keys(k), value] for k, value in usage.extra_indexes]
            if usage.stream:
                key, maxlen, entry = usage.stream
                flat = [str(v) for pair in entry.items() for v in pair]
                payload["x"] = [keys(key), maxlen, flat]
        if not payload["a"]:
            payload.pop("a")  # an empty list would reach Lua as an empty object
        if not keys.keys:
            return
        await self._settle(keys=keys.keys, args=[json.dumps(payload)])

    async def renew(self, keys, member, lease_ms):
        if keys:
            return bool(await self._renew(keys=list(keys), args=[member, lease_ms]))
        return True

    async def observe(self, key, member, data, ttl_ms=30000):
        await self._observe(keys=[key, key + ":data"],
                            args=["write", member, json.dumps(data) if data is not None else "", ttl_ms])

    async def observations(self, key):
        raw = await self._observe(keys=[key, key + ":data"], args=["read"])
        return [json.loads(value) for value in raw]

    async def cooldown(self, key, ms):
        await self._redis.set(key, "1", px=max(1, int(ms)))

    async def read_hashes(self, keys):
        async with self._redis.pipeline(transaction=False) as pipe:
            for key in keys:
                pipe.hgetall(key)
            rows = await pipe.execute()
        return [{k: int(v) for k, v in row.items()} for row in rows]

    async def members(self, key):
        return set(await self._redis.smembers(key))

    async def recent(self, key, count):
        return [entry for _, entry in await self._redis.xrevrange(key, count=count)]

    async def close(self):
        await self._redis.aclose()


class InProcessBackend:
    """The same arithmetic in memory, for tests and single-process use.

    Limits are real but PER PROCESS: several workers each staying under a
    quota will blow it together. Use Redis anywhere more than one process
    shares an account.
    """

    def __init__(self, clock=None):
        self._clock = clock or (lambda: time.time() * 1000)
        self._lock = threading.Lock()
        self._tat: dict[str, float] = {}
        self._rates: dict[str, float] = {}
        self._settled: dict[str, float] = {}
        self._settled_expiry = deque()
        self._observations: dict[str, dict[str, tuple[float, dict]]] = defaultdict(dict)
        self._expiry: dict[str, float] = {}  # cooldowns
        self._leases: dict[str, dict[str, float]] = defaultdict(dict)
        self._counters: dict[str, int] = defaultdict(int)
        self._hashes: dict[str, dict[str, int]] = defaultdict(lambda: defaultdict(int))
        self._sets: dict[str, set[str]] = defaultdict(set)
        self._streams: dict[str, list[dict[str, str]]] = defaultdict(list)

    def _fit(self, buckets, now):
        """(tats, score) when every bucket has room, else (None, index, wait)."""
        tats, score = [], 0.0
        for j, b in enumerate(buckets, start=1):
            cost = b.units * b.per_unit_ms
            if cost > b.window_ms:
                return None, j, -1
            old_rate = self._rates.get(b.key, b.per_unit_ms)
            debt = max(0, self._tat.get(b.key, now) - now) / old_rate
            self._tat[b.key] = now + debt * b.per_unit_ms
            self._rates[b.key] = b.per_unit_ms
            new_tat = self._tat[b.key] + cost
            if new_tat - now > b.window_ms:
                return None, j, new_tat - now - b.window_ms
            tats.append(new_tat)
            score = max(score, (new_tat - now) / b.window_ms)
        return tats, score, 0

    def _evaluate(self, cand: CandidateSpec, now: float):
        expires = self._expiry.get(cand.cooldown_key, 0)
        if expires > now:
            return None, "cooldown", expires - now
        tats, a, wait = self._fit(cand.buckets, now)
        if tats is None:
            return None, f"{'too_large' if wait < 0 else 'full'}:{a}", wait
        score, src, src_tats = a, None, None
        if cand.sources_required and not cand.sources:
            return None, "reserved", -1
        if cand.sources:
            best_wait, first_fail = -1, None
            for g, group in enumerate(cand.sources, start=1):
                gt, ga, gw = self._fit(group, now)
                if gt is not None:
                    src, src_tats, score = g - 1, gt, max(score, ga)
                    break
                first_fail = first_fail or f"{g}:{ga}"
                if gw >= 0 and (best_wait < 0 or gw < best_wait):
                    best_wait = gw
            if src is None:
                return None, f"no_source:{first_fail}", best_wait
        pool_sources, pool_tats = [], []
        for pool in cand.quota_pools:
            selected, best_wait = None, -1
            for i, bucket in enumerate(pool):
                bt, _, bw = self._fit([bucket], now)
                if bt is not None:
                    selected = i
                    pool_tats.append(bt[0])
                    break
                if bw >= 0 and (best_wait < 0 or bw < best_wait):
                    best_wait = bw
            if selected is None:
                return None, "task_reserved", best_wait
            pool_sources.append(selected)

        def available(check):
            key, limit = check
            leases = self._leases[key]
            for m in [m for m, exp in leases.items() if exp <= now]:
                del leases[m]
            return len(leases) < limit

        checks = list(cand.concurrency_checks)
        if cand.concurrency:
            checks.append(cand.concurrency)
        for check in checks:
            if not available(check):
                return None, "busy", 50
        conc_sources = []
        for pool in cand.concurrency_pools:
            selected = next((i for i, check in enumerate(pool) if available(check)), None)
            if selected is None:
                return None, "task_reserved", 50 if pool else -1
            conc_sources.append(selected)
        return (tats, src, src_tats, pool_sources, pool_tats, conc_sources), score, 0

    async def acquire(self, candidates, *, mode, rr_key, member, lease_ms,
                      version_key=None, version=None):
        with self._lock:
            now = self._clock()
            order = list(range(len(candidates)))
            if rr_key and len(candidates) > 1:
                self._counters[rr_key] += 1
                shift = (self._counters[rr_key] - 1) % len(candidates)
                order = order[shift:] + order[:shift]
            why = [""] * len(candidates)
            min_wait: float | None = None
            best = None
            for ci in order:
                plan, a, b = self._evaluate(candidates[ci], now)
                if plan is not None:
                    if mode != "least":
                        self._commit(candidates[ci], plan, now, member, lease_ms)
                        return AcquireResult(index=ci, source=plan[1],
                                             pool_sources=tuple(plan[3]), concurrency_sources=tuple(plan[5]))
                    if best is None or a < best[1]:
                        best = (ci, a, plan)
                else:
                    why[ci] = a
                    if b >= 0 and (min_wait is None or b < min_wait):
                        min_wait = b
            if best is not None:
                self._commit(candidates[best[0]], best[2], now, member, lease_ms)
                return AcquireResult(index=best[0], source=best[2][1],
                                     pool_sources=tuple(best[2][3]), concurrency_sources=tuple(best[2][5]))
            return AcquireResult(
                index=None,
                wait_ms=min_wait,
                reasons=tuple(_reason(r, c) for r, c in zip(why, candidates)),
            )

    def _commit(self, cand, plan, now, member, lease_ms):
        tats, src, src_tats, pool_sources, pool_tats, conc_sources = plan
        for b, tat in zip(cand.buckets, tats):
            self._tat[b.key] = tat
        if src is not None:
            for b, tat in zip(cand.sources[src], src_tats):
                self._tat[b.key] = tat
        if cand.concurrency:
            self._leases[cand.concurrency[0]][member] = now + lease_ms
        for pool, i, tat in zip(cand.quota_pools, pool_sources, pool_tats):
            self._tat[pool[i].key] = tat
        for key, _ in cand.concurrency_checks:
            self._leases[key][member] = now + lease_ms
        for pool, i in zip(cand.concurrency_pools, conc_sources):
            self._leases[pool[i][0]][member] = now + lease_ms

    async def settle(self, adjustments, *, concurrency, usage, concurrency_keys=(), member="",
                     settlement_key=None):
        with self._lock:
            now = self._clock()
            while self._settled_expiry and self._settled_expiry[0][0] <= now:
                _, expired = self._settled_expiry.popleft()
                self._settled.pop(expired, None)
            if settlement_key and settlement_key in self._settled:
                return
            for a in adjustments:
                tat = self._tat.get(a.key, now)
                rate = self._rates.get(a.key, a.per_unit_ms)
                if a.delta_units < 0:
                    tat = max(now, tat + a.delta_units * rate)
                else:
                    tat = max(tat, now) + a.delta_units * rate
                self._tat[a.key] = tat
            if concurrency:
                self._leases[concurrency[0]].pop(concurrency[1], None)
            for key in concurrency_keys:
                self._leases[key].pop(member, None)
            if usage:
                for key, _ttl in usage.rollup_keys:
                    for f, v in usage.fields.items():
                        if v:
                            self._hashes[key][f] += v
                if usage.index:
                    self._sets[usage.index[0]].add(usage.index[1])
                for key, value in usage.extra_indexes:
                    self._sets[key].add(value)
                if usage.stream:
                    key, maxlen, entry = usage.stream
                    stream = self._streams[key]
                    stream.append(dict(entry))
                    del stream[:-maxlen]
            if settlement_key:
                self._settled[settlement_key] = now + 3600000
                self._settled_expiry.append((now + 3600000, settlement_key))

    async def renew(self, keys, member, lease_ms):
        with self._lock:
            now = self._clock()
            if any(self._leases[key].get(member, 0) <= now for key in keys):
                return False
            for key in keys:
                self._leases[key][member] = now + lease_ms
            return True

    async def observe(self, key, member, data, ttl_ms=30000):
        with self._lock:
            if data is None:
                self._observations[key].pop(member, None)
            else:
                self._observations[key][member] = (self._clock() + ttl_ms, dict(data))

    async def observations(self, key):
        with self._lock:
            now = self._clock()
            entries = self._observations[key]
            for member in [m for m, (expiry, _) in entries.items() if expiry <= now]:
                del entries[member]
            return [dict(data) for _, data in entries.values()]

    async def cooldown(self, key, ms):
        with self._lock:
            self._expiry[key] = self._clock() + ms

    async def read_hashes(self, keys):
        return [dict(self._hashes.get(k, {})) for k in keys]

    async def members(self, key):
        return set(self._sets.get(key, set()))

    async def recent(self, key, count):
        return list(reversed(self._streams.get(key, [])[-count:]))

    async def close(self):
        pass


def lease_ms_for(timeout_seconds: float) -> int:
    """A concurrency lease outlives the request timeout, so a crashed worker's
    slot frees itself instead of shrinking the pool forever."""
    return math.ceil(timeout_seconds * 1000) + 30_000


__all__ = [
    "AcquireResult", "Adjustment", "Backend", "BucketSpec", "CandidateSpec",
    "InProcessBackend", "RedisBackend", "UsageWrite", "lease_ms_for",
]
