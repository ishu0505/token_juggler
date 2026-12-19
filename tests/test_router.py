"""Routing behaviour with fake adapters: which deployment runs, what happens
when one fails, and whether usage and cost land in the tracker."""

import asyncio
import dataclasses

import pytest
from pydantic import BaseModel

from tests.conftest import make_registry
from tokenjuggler import TokenJuggler
from tokenjuggler.adapters import (
    AdapterResult,
    BadRequest,
    DeploymentError,
    RateLimited,
    Transient,
)
from tokenjuggler.limiter import InProcessBackend
from tokenjuggler.router import AllRoutesFailed, NoCapableDeployment, QuotaExceeded
from tokenjuggler.settings import WireApi
from tokenjuggler.types import File, Usage


class FakeAdapter:
    """Scripted per model_id: a list of outcomes consumed in order; the last
    one repeats. An outcome is an exception class or 'ok'."""

    def __init__(self, script=None, usage=None):
        self.script = script or {}
        self.usage = usage or Usage(100, 20)
        self.calls: list[str] = []

    async def call(self, dep, request):
        self.calls.append(dep.model_id)
        steps = self.script.get(dep.model_id, ["ok"])
        step = steps.pop(0) if len(steps) > 1 else steps[0]
        if step != "ok":
            if step is RateLimited:
                raise RateLimited("429", retry_after=30)
            raise step(f"{step.__name__} from {dep.model_id}")
        return AdapterResult(text='{"city": "Paris"}', usage=self.usage)

    async def close(self):
        pass


def make_td(fake, *, limits=None, models=None, backend=None, **kw):
    registry = make_registry(limits=limits or {"rps": 100}, models=models, **kw)
    adapters = {api: fake for api in WireApi}
    return TokenJuggler(registry.config, backend=backend or InProcessBackend(), adapters=adapters,
                      environ={"KEY_A": "a", "KEY_B": "b", "KEY_C": "c"}, project="proj")


async def test_the_first_deployment_serves_when_healthy():
    fake = FakeAdapter()
    tj = make_td(fake)
    r = await tj.generate("m", "hi")
    assert r.deployment == "m@a"
    assert [a.outcome for a in r.attempts] == ["ok"]


@pytest.mark.parametrize("failure", [RateLimited, Transient, DeploymentError])
async def test_a_failing_deployment_fails_over_and_is_not_retried(failure):
    fake = FakeAdapter({"m-a": [failure]})
    tj = make_td(fake)
    r = await tj.generate("m", "hi")
    assert r.deployment == "m@b"
    assert fake.calls == ["m-a", "m-b"]  # m-a tried exactly once


async def test_a_bad_request_is_raised_not_failed_over():
    fake = FakeAdapter({"m-a": [BadRequest]})
    tj = make_td(fake)
    with pytest.raises(BadRequest):
        await tj.generate("m", "hi")
    assert fake.calls == ["m-a"]


async def test_a_429_benches_the_route_for_later_requests_then_it_comes_back():
    now = [1_000_000.0]
    fake = FakeAdapter({"m-a": [RateLimited, "ok"]})
    tj = make_td(fake)
    tj.limiter.backend = tj.tracker._backend = InProcessBackend(clock=lambda: now[0])
    first = await tj.generate("m", "hi")
    assert first.deployment == "m@b"
    second = await tj.generate("m", "hi")
    assert second.deployment == "m@b"  # m@a is cooling down (retry-after 30s)
    now[0] += 31_000
    third = await tj.generate("m", "hi")
    assert third.deployment == "m@a"  # priority routing switched back on its own


async def test_full_primary_spills_to_secondary_then_to_fallback_model():
    models = {
        "m": {"family": "gpt", "deployments": [{"account": "a", "model_id": "m-a"}],
              "routing": {"fallbacks": ["f"]}},
        "f": {"family": "gpt", "deployments": [{"account": "b", "model_id": "f-b"}]},
    }
    fake = FakeAdapter()
    tj = make_td(fake, limits={"rps": 2}, models=models)
    served = [(await tj.generate("m", "hi", max_wait_seconds=0)).deployment for _ in range(4)]
    assert served == ["m@a", "m@a", "f@b", "f@b"]
    with pytest.raises(QuotaExceeded):
        await tj.generate("m", "hi", max_wait_seconds=0)


async def test_when_everything_is_full_the_call_waits_for_capacity():
    fake = FakeAdapter()
    tj = make_td(fake, limits={"rps": 10}, deployments=[{"account": "a", "model_id": "m-a"}])
    for _ in range(10):
        await tj.generate("m", "hi")
    loop = asyncio.get_running_loop()
    start = loop.time()
    r = await tj.generate("m", "hi", max_wait_seconds=5)
    assert r.deployment == "m@a"
    assert 0.05 < loop.time() - start < 1.0  # one unit refills in 100ms at 10 rps


async def test_capability_filter_skips_routes_that_cannot_take_the_payload():
    models = {"m": {
        "family": "gemini",
        "capabilities": ["text", "audio"],
        "deployments": [
            {"account": "a", "model_id": "m-a", "exclude_capabilities": ["audio"],
             "api": "genai_generate_content"},
            {"account": "b", "model_id": "m-b", "api": "genai_generate_content"},
        ],
    }}
    fake = FakeAdapter()
    tj = make_td(fake, models=models)
    r = await tj.generate("m", [File(b"RIFF", "audio/wav")])
    assert r.deployment == "m@b"


async def test_no_capable_route_is_an_immediate_clear_error():
    fake = FakeAdapter()
    tj = make_td(fake)  # gpt-style model with default caps: no audio
    with pytest.raises(NoCapableDeployment):
        await tj.generate("m", [File(b"RIFF", "audio/wav")])
    assert fake.calls == []


async def test_all_routes_failing_raises_with_every_attempt_listed():
    fake = FakeAdapter({"m-a": [Transient], "m-b": [DeploymentError]})
    tj = make_td(fake)
    with pytest.raises(AllRoutesFailed) as info:
        await tj.generate("m", "hi")
    assert [a.outcome for a in info.value.attempts] == ["transient", "deployment_error"]


async def test_retry_never_resends_generation_to_the_same_route():
    # Matches the Rust gateway (D-003): with retry on, generation still gets one attempt
    # per deployment and fails over; only embeddings may retry the same deployment.
    registry = make_registry(limits={"rps": 100})
    raw = registry.config.model_dump()
    raw["defaults"]["retry"] = {"enabled": True, "max_attempts": 2, "base_delay_seconds": 0.01}
    from tokenjuggler.router import _attempts_allowed
    from tokenjuggler.settings import Config

    fake = FakeAdapter({"m-a": [Transient, "ok"]})
    tj = TokenJuggler(Config.model_validate(raw), backend=InProcessBackend(),
                    adapters={api: fake for api in WireApi},
                    environ={"KEY_A": "a", "KEY_B": "b"})
    r = await tj.generate("m", "hi")
    assert r.deployment == "m@b"
    assert fake.calls == ["m-a", "m-b"]

    retry = tj.router._defaults.retry
    dep = registry.deployments["m@a"]
    assert _attempts_allowed(retry, dep) == 1
    assert _attempts_allowed(retry, dataclasses.replace(dep, api=WireApi.OPENAI_EMBEDDINGS)) == 2


class City(BaseModel):
    city: str


async def test_usage_and_cost_are_tracked_per_project_and_deployment(backend):
    models = {"m": {
        "family": "claude",
        "price": {"input_per_mtok": 2.0, "output_per_mtok": 10.0},
        "deployments": [
            {"account": "a", "model_id": "m-a", "api": "anthropic_messages"},
            {"account": "b", "model_id": "m-b", "api": "anthropic_messages"},
        ],
    }}
    records = []
    fake = FakeAdapter({"m-a": [RateLimited]}, usage=Usage(1000, 200))
    tj = make_td(fake, models=models, backend=backend)
    tj.router.on_call = records.append
    r = await tj.generate("m", "hi", response_schema=City)
    assert r.parsed == City(city="Paris")
    assert r.cost_usd == pytest.approx((1000 * 2 + 200 * 10) / 1e6)

    rows = {row["deployment"]: row for row in await tj.usage()}
    assert rows["m@b"]["requests"] == 1 and rows["m@b"]["errors"] == 0
    assert rows["m@b"]["input_tokens"] == 1000
    assert rows["m@b"]["cost_usd"] == pytest.approx(0.004)
    assert rows["m@a"]["errors"] == 1
    assert [rec.outcome for rec in records] == ["rate_limited", "ok"]
    assert (await tj.recent_calls(1))[0]["deployment"] == "m@b"


async def test_a_429_refunds_its_input_estimate():
    # Two models share account a's input_tpm. A 429 on m must not keep m's input
    # estimate charged, or n (same account) would be starved.
    from tokenjuggler.estimate import estimate_input_tokens
    from tokenjuggler.settings import EstimationConfig, Family
    from tokenjuggler.types import Request, Text

    prompt = "x" * 2_000
    estimate = estimate_input_tokens(Request(model="m", parts=[Text(prompt)]), Family.GPT,
                                     EstimationConfig())
    accounts = {"a": {"provider": "openai", "api_key_env": "KEY_A",
                      "limits": {"input_tpm": int(estimate * 1.5)}}}
    models = {
        "m": {"family": "gpt", "deployments": [{"account": "a", "model_id": "m-a"}]},
        "n": {"family": "gpt", "deployments": [{"account": "a", "model_id": "n-a"}]},
    }
    now = [1_000_000.0]
    fake = FakeAdapter({"m-a": [RateLimited]})
    tj = make_td(fake, models=models, accounts=accounts, backend=InProcessBackend(clock=lambda: now[0]))
    with pytest.raises(AllRoutesFailed):
        await tj.generate("m", prompt, max_wait_seconds=0)
    r = await tj.generate("n", prompt, max_wait_seconds=0)
    assert r.deployment == "n@a"
    assert fake.calls == ["m-a", "n-a"]


@pytest.mark.parametrize("failure", [Transient, DeploymentError, RateLimited])
async def test_failover_to_an_untried_route_works_with_max_wait_zero(failure):
    # Same case as the gateway's failover_to_an_untried_deployment_works_with_max_wait_zero.
    fake = FakeAdapter({"m-a": [failure], "m-b": ["ok"]})
    tj = make_td(fake)
    r = await tj.generate("m", "hi", max_wait_seconds=0)
    assert r.deployment == "m@b"
    assert fake.calls == ["m-a", "m-b"]


@pytest.mark.parametrize("usage,expected", [
    (None, (None, None)),                                            # no usage at all
    ({"input_tokens": 40}, (40, None)),                               # output missing
    ({"input_tokens": 40, "output_tokens": 5,
      "cache_read_input_tokens": "9"}, (40, 5)),                      # non-numeric cache
])
async def test_missing_usage_settles_on_the_reservation_and_is_marked_estimated(usage, expected):
    from types import SimpleNamespace

    from tokenjuggler.adapters.anthropic_messages import parse_response

    reply = parse_response(SimpleNamespace(
        usage=SimpleNamespace(**usage) if usage else None, content=[], stop_reason="end_turn"))

    class ReplyAdapter(FakeAdapter):
        async def call(self, dep, request):
            self.calls.append(dep.model_id)
            return reply

    records = []
    tj = make_td(ReplyAdapter(), limits={"rps": 100})
    tj.router.on_call = records.append
    r = await tj.generate("m", "hi", max_output_tokens=300)
    rec = records[-1]
    assert rec.usage_estimated is True
    want_in, want_out = expected
    assert r.usage.input_tokens == (want_in if want_in is not None else rec.usage.input_tokens)
    assert r.usage.input_tokens > 0
    assert r.usage.output_tokens == (want_out if want_out is not None else 300)
