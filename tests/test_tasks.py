import asyncio

import pytest
import yaml
from pydantic import ValidationError

from tests.conftest import ENV, make_registry
from tests.test_router import FakeAdapter
from tokenjuggler import QuotaExceeded, TokenJuggler
from tokenjuggler.adapters import RateLimited
from tokenjuggler.central import CentralConfig
from tokenjuggler.limiter import Cost, Limiter
from tokenjuggler.settings import WireApi
from tokenjuggler.types import Usage


def registry(project):
    return make_registry(projects={"p": project})


async def acquire(limiter, reg, task=None, dep="m@a", cost=None):
    return await limiter.acquire([reg.deployments[dep]], [cost or Cost(1, 1)], task_id=task)


async def test_task_rpm_is_shared_across_routes_and_limiter_instances(backend):
    reg = registry({"tasks": {"search": {"limits": {"rpm": 1}}}})
    a, b = Limiter(reg, backend, project="p"), Limiter(reg, backend, project="p")
    hold, _ = await acquire(a, reg, "search")
    await a.settle(hold, actual=Cost(1, 1))
    hold, result = await acquire(b, reg, "search", "m@b")
    assert hold is None and "task search rpm" in result.reasons[0]


async def test_task_token_cap_cannot_be_bypassed_by_changing_routes(backend):
    reg = registry({"tasks": {"search": {"limits": {"tpm": 4}}}})
    limiter = Limiter(reg, backend, project="p")
    for dep in ["m@a", "m@b"]:
        hold, _ = await acquire(limiter, reg, "search", dep)
        assert hold
        await limiter.settle(hold, actual=Cost(1, 1))
    hold, _ = await acquire(limiter, reg, "search")
    assert hold is None


async def test_project_and_task_concurrency_are_independent_and_atomic(backend):
    reg = registry({"limits": {"max_concurrent": 2}, "tasks": {
        "search": {"limits": {"max_concurrent": 1}},
        "batch": {"limits": {"max_concurrent": 2}},
    }})
    limiter = Limiter(reg, backend, project="p")
    first, _ = await acquire(limiter, reg, "search")
    assert first
    assert (await acquire(limiter, reg, "search", "m@b"))[0] is None
    second, _ = await acquire(limiter, reg, "batch", "m@b")
    assert second
    assert (await acquire(limiter, reg, "batch"))[0] is None
    await limiter.settle(first, actual=Cost(1, 1))
    third, _ = await acquire(limiter, reg, "batch")
    assert third
    await limiter.settle(second, actual=Cost(1, 1))
    await limiter.settle(third, actual=Cost(1, 1))


async def test_dedicated_rate_capacity_is_protected_from_untagged_calls(backend):
    reg = registry({"limits": {"rpm": 4, "tpm": 8}, "tasks": {
        "search": {"reserve": {"rpm": 2, "tpm": 4}}, "batch": {},
    }})
    limiter = Limiter(reg, backend, project="p")
    for _ in range(2):
        hold, _ = await acquire(limiter, reg)
        assert hold
        await limiter.settle(hold, actual=Cost(1, 1))
    assert (await acquire(limiter, reg, "batch"))[0] is None
    for _ in range(2):
        hold, _ = await acquire(limiter, reg, "search", "m@b")
        assert hold
        await limiter.settle(hold, actual=Cost(1, 1))


@pytest.mark.parametrize("lend", [False, True])
async def test_reserved_slots_and_optional_borrowing(backend, lend):
    reg = registry({"limits": {"max_concurrent": 2}, "tasks": {
        "search": {"reserve": {"max_concurrent": 1}, "lend_idle": lend}, "batch": {},
    }})
    limiter = Limiter(reg, backend, project="p")
    first, _ = await acquire(limiter, reg, "batch")
    second, _ = await acquire(limiter, reg, "batch", "m@b")
    assert bool(second) is lend
    owner, _ = await acquire(limiter, reg, "search")
    assert bool(owner) is (not lend)
    if second:
        await limiter.settle(second, actual=Cost(1, 1))
        owner, _ = await acquire(limiter, reg, "search")
        assert owner
    await limiter.settle(first, actual=Cost(1, 1))
    await limiter.settle(owner, actual=Cost(1, 1))


async def test_unknown_and_paused_tasks_fail_before_reserving(backend):
    reg = registry({"tasks": {"paused": {"enabled": False}}})
    limiter = Limiter(reg, backend, project="p")
    with pytest.raises(ValueError, match="unknown task"):
        await acquire(limiter, reg, "missing")
    with pytest.raises(ValueError, match="paused"):
        await acquire(limiter, reg, "paused")


@pytest.mark.parametrize("project", [
    {"tasks": {"x": {"reserve": {"rpm": 1}}}},
    {"limits": {"rpm": 3}, "tasks": {"x": {"reserve": {"rpm": 4}}}},
    {"limits": {"rpm": 3}, "tasks": {"x": {"limits": {"rpm": 1}, "reserve": {"rpm": 2}}}},
    {"tasks": {"bad:id": {}}},
    {"tasks": {"x": {"limits": {"max_concurrent": -1}}}},
])
def test_invalid_task_policies_are_rejected(project):
    with pytest.raises(ValidationError):
        registry(project)


async def test_condition_selects_task_and_job_is_only_tracking(backend):
    reg = registry({"tasks": {"search": {"limits": {"rpm": 1}}, "batch": {}}})
    fake = FakeAdapter(usage=Usage(1, 1))
    tj = TokenJuggler(reg.config, project="p", backend=backend, environ=ENV,
                      adapters={api: fake for api in WireApi})
    with tj.task("search", job_id="job-1"):
        await tj.generate("m", "hi", max_output_tokens=1)
    with pytest.raises(QuotaExceeded):
        await tj.generate("m", "hi", task_id="search", job_id="job-2", max_wait_seconds=0)
    await tj.generate("m", "hi", task_id="batch", max_output_tokens=1)
    rows = await tj.usage(by_task=True)
    assert {r["task_id"]: r["requests"] for r in rows} == {"search": 1, "batch": 1}
    records = await tj.recent_calls()
    assert records[1]["job_id"] == "job-1" and records[1]["task_id"] == "search"
    await tj.aclose()


async def test_failover_still_obeys_the_task_attempt_budget(backend):
    reg = registry({"tasks": {"search": {"limits": {"rpm": 1}}}})
    fake = FakeAdapter({"m-a": [RateLimited]}, usage=Usage(1, 1))
    tj = TokenJuggler(reg.config, project="p", backend=backend, environ=ENV,
                      adapters={api: fake for api in WireApi})
    with pytest.raises(QuotaExceeded):
        await tj.generate("m", "hi", task_id="search", max_output_tokens=1, max_wait_seconds=0)
    assert fake.calls == ["m-a"]
    await tj.aclose()


async def test_live_reduction_keeps_running_calls_and_blocks_new_ones(backend):
    first = registry({"tasks": {"x": {"limits": {"max_concurrent": 2}}}})
    old = Limiter(first, backend, project="p")
    holds = [(await acquire(old, first, "x"))[0] for _ in range(2)]
    reduced = registry({"tasks": {"x": {"limits": {"max_concurrent": 1}}}})
    new = Limiter(reduced, backend, project="p")
    assert (await acquire(new, reduced, "x", "m@b"))[0] is None
    await old.settle(holds[0], actual=Cost(1, 1))
    assert (await acquire(new, reduced, "x", "m@b"))[0] is None
    await old.settle(holds[1], actual=Cost(1, 1))
    admitted, _ = await acquire(new, reduced, "x", "m@b")
    assert admitted
    await new.settle(admitted, actual=Cost(1, 1))


async def test_live_rate_reduction_preserves_debt_and_old_hold_refunds(backend):
    first = registry({"tasks": {"x": {"limits": {"tpm": 100}}}})
    old = Limiter(first, backend, project="p")
    hold, _ = await acquire(old, first, "x", cost=Cost(1, 49))
    reduced = registry({"tasks": {"x": {"limits": {"tpm": 10}}}})
    new = Limiter(reduced, backend, project="p")
    assert (await acquire(new, reduced, "x"))[0] is None
    await old.settle(hold, actual=Cost(1, 1))
    admitted, _ = await acquire(new, reduced, "x")
    assert admitted  # Refund uses the current rate, not the old ms/token.
    await new.settle(admitted, actual=Cost(1, 1))


async def test_parallel_calls_cannot_race_past_task_concurrency(backend):
    reg = registry({"tasks": {"x": {"limits": {"max_concurrent": 2}}}})
    limiters = [Limiter(reg, backend, project="p") for _ in range(20)]
    results = await asyncio.gather(*(acquire(l, reg, "x", "m@a" if i % 2 else "m@b")
                                    for i, l in enumerate(limiters)))
    assert sum(hold is not None for hold, _ in results) == 2
    for limiter, (hold, _) in zip(limiters, results):
        if hold:
            await limiter.settle(hold, actual=Cost(1, 1))


async def test_pending_call_uses_new_central_task_policy():
    import fakeredis

    from tokenjuggler.limiter import RedisBackend

    redis = fakeredis.FakeAsyncRedis(decode_responses=True)
    reg = registry({"tasks": {"x": {"limits": {"max_concurrent": 1}}}})
    central = CentralConfig(redis, "tj")
    await central.push(yaml.safe_dump(reg.config.model_dump(mode="json")))
    tj = await TokenJuggler.connect("redis://unused", project="p", refresh_seconds=0,
        backend=RedisBackend(redis), environ=ENV,
        adapters={api: FakeAdapter(usage=Usage(1, 1)) for api in WireApi})
    hold, _ = await acquire(tj.limiter, tj.registry, "x")
    pending = asyncio.create_task(tj.generate("m", "hi", task_id="x", max_output_tokens=1,
                                              max_wait_seconds=2))
    await asyncio.sleep(0.1)
    assert not pending.done()
    raw = reg.config.model_dump(mode="json")
    raw["projects"]["p"]["tasks"]["x"]["limits"]["max_concurrent"] = 2
    await central.push(yaml.safe_dump(raw))
    await asyncio.wait_for(pending, timeout=1)
    assert tj.config_version == 2
    await tj.limiter.settle(hold, actual=Cost(1, 1))
    await tj.aclose()


async def test_settlement_retry_after_lost_ack_does_not_double_refund_or_usage(backend):
    from tokenjuggler.tracking import CallRecord, Tracker

    reg = registry({"tasks": {"x": {"limits": {"tpm": 10}}}})
    limiter = Limiter(reg, backend, project="p")
    tracker = Tracker(backend, "tj")
    hold, _ = await acquire(limiter, reg, "x", cost=Cost(1, 9))
    write = tracker.usage_write(CallRecord("p", "m", "m@a", "openai", "ok", usage=Usage(1, 1)))
    original = backend.settle

    async def lost_ack(*args, **kwargs):
        await original(*args, **kwargs)
        raise asyncio.CancelledError()

    backend.settle = lost_ack
    with pytest.raises(asyncio.CancelledError):
        await limiter.settle(hold, actual=Cost(1, 1), usage=write)
    backend.settle = original
    await limiter.settle(hold, actual=Cost(1, 1), usage=write)
    assert (await tracker.usage())[0]["requests"] == 1
    # Remaining capacity is eight, not a freshly reset bucket.
    second, _ = await acquire(limiter, reg, "x", cost=Cost(1, 7))
    assert second
    assert (await acquire(limiter, reg, "x"))[0] is None
    await limiter.settle(second, actual=Cost(1, 7))


async def test_runtime_observations_expire_after_worker_death(backend):
    await backend.observe("{tj}:runtime:calls", "dead", {"state": "active"}, ttl_ms=10)
    assert len(await backend.observations("{tj}:runtime:calls")) == 1
    await asyncio.sleep(.03)
    assert await backend.observations("{tj}:runtime:calls") == []


async def test_reservation_sources_are_selected_independently_per_resource(backend):
    reg = registry({"limits": {"rpm": 4, "tpm": 12}, "tasks": {
        "x": {"reserve": {"rpm": 1, "tpm": 10}}}})
    limiter = Limiter(reg, backend, project="p")
    first, _ = await acquire(limiter, reg, "x", cost=Cost(1, 4))
    await limiter.settle(first, actual=Cost(1, 4))
    second, _ = await acquire(limiter, reg, "x", cost=Cost(1, 4))
    # RPM comes from shared capacity, TPM from the task's own reserve.
    assert second
    await limiter.settle(second, actual=Cost(1, 1))


@pytest.mark.parametrize("lend", [False, True])
async def test_rate_reserves_are_lent_only_when_enabled(backend, lend):
    reg = registry({"limits": {"rpm": 2}, "tasks": {
        "search": {"reserve": {"rpm": 1}, "lend_idle": lend}, "batch": {}}})
    limiter = Limiter(reg, backend, project="p")
    first, _ = await acquire(limiter, reg, "batch")
    assert first
    second, _ = await acquire(limiter, reg, "batch", "m@b")
    assert bool(second) is lend
    owner, _ = await acquire(limiter, reg, "search")
    assert bool(owner) is (not lend)
    for hold in [first, second, owner]:
        if hold:
            await limiter.settle(hold, actual=Cost(1, 1))


async def test_task_identity_is_isolated_between_projects_and_coroutines(backend):
    reg = make_registry(projects={p: {"tasks": {"x": {"limits": {"rpm": 1}}, "y": {}}}
                                  for p in ["p", "q"]})
    fake = FakeAdapter(usage=Usage(1, 1))
    clients = [TokenJuggler(reg.config, project=p, backend=backend, environ=ENV,
                           adapters={api: fake for api in WireApi}) for p in ["p", "q"]]

    async def generate(tj, task):
        with tj.task(task, job_id=tj.project + task):
            await asyncio.sleep(0)
            await tj.generate("m", "hi", max_output_tokens=1, max_wait_seconds=0)

    await asyncio.gather(generate(clients[0], "x"), generate(clients[0], "y"),
                         generate(clients[1], "x"))
    records = await clients[0].recent_calls()
    assert {(r["project"], r["task_id"], r["job_id"]) for r in records} == {
        ("p", "x", "px"), ("p", "y", "py"), ("q", "x", "qx")}
    for tj in clients:
        await tj.aclose()


def test_sync_generation_preserves_task_context_and_can_close_from_another_loop():
    from tokenjuggler.limiter import InProcessBackend

    reg = registry({"tasks": {"x": {"limits": {"rpm": 2}}}})
    fake = FakeAdapter(usage=Usage(1, 1))
    tj = TokenJuggler(reg.config, project="p", backend=InProcessBackend(), environ=ENV,
                      adapters={api: fake for api in WireApi})
    with tj.task("x", job_id="sync-job"):
        tj.generate_sync("m", "hi", max_output_tokens=1)
    record = asyncio.run(tj.recent_calls())[0]
    assert record["task_id"] == "x" and record["job_id"] == "sync-job"
    asyncio.run(tj.aclose())
