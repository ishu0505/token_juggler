import asyncio

import httpx
import httpx2
import pytest

from tests.conftest import ENV, make_registry
from tokenjuggler import TokenJuggler
from tokenjuggler.limiter import Cost
from tokenjuggler.native.transport import RoutingCore


@pytest.mark.parametrize("lib", [httpx, httpx2])
async def test_stream_owns_concurrency_until_consumed_or_closed(lib, backend):
    registry = make_registry(limits={"max_concurrent": 1},
                             deployments=[{"account": "a", "model_id": "x"}])
    tj = TokenJuggler(registry.config, backend=backend, environ=ENV)
    core = RoutingCore(tj, "m")

    class Stream(lib.AsyncByteStream):
        async def __aiter__(self):
            yield b'data: {"type":"response.completed"}\n\n'

        async def aclose(self):
            pass

    async def send(request):
        return lib.Response(200, stream=Stream())

    request = lib.Request("POST", "https://tokenjuggler.invalid/v1/responses",
                          json={"model": "m", "input": "hi", "stream": True,
                                "max_output_tokens": 8})
    response = await core.route(lib, request, send)
    dep = tj.registry.deployments["m@a"]
    hold, result = await tj.limiter.acquire([dep], [Cost(1, 1)])
    assert hold is None and "busy" in result.reasons[0]
    await response.aclose()
    hold, _ = await tj.limiter.acquire([dep], [Cost(1, 1)])
    assert hold is not None
    await tj.limiter.settle(hold, actual=Cost(1, 1))
    assert len(await tj.recent_calls()) == 1
    await tj.aclose()


async def test_cancelled_unified_call_releases_concurrency(backend):
    registry = make_registry(limits={"max_concurrent": 1},
                             deployments=[{"account": "a", "model_id": "x"}])
    entered = asyncio.Event()

    class Adapter:
        async def call(self, dep, request):
            entered.set()
            await asyncio.Event().wait()

        async def close(self):
            pass

    adapter = Adapter()
    tj = TokenJuggler(registry.config, backend=backend, environ=ENV,
                      adapters={dep.api: adapter for dep in registry.deployments.values()})
    call = asyncio.create_task(tj.generate("m", "hi"))
    await entered.wait()
    call.cancel()
    with pytest.raises(asyncio.CancelledError):
        await call
    hold, _ = await tj.limiter.acquire([tj.registry.deployments["m@a"]], [Cost(1, 1)])
    assert hold is not None
    await tj.limiter.settle(hold, actual=Cost(1, 1))
    await tj.aclose()


@pytest.mark.parametrize("lib", [httpx, httpx2])
@pytest.mark.parametrize("failure", [False, True])
async def test_stream_exhaustion_or_failure_releases_all_scopes(lib, backend, failure):
    reg = make_registry(limits={"max_concurrent": 1},
        deployments=[{"account": "a", "model_id": "x"}],
        projects={"p": {"limits": {"max_concurrent": 1}, "tasks": {
            "x": {"limits": {"max_concurrent": 1}, "reserve": {"max_concurrent": 1}}}}})
    tj = TokenJuggler(reg.config, backend=backend, environ=ENV, project="p")

    class Stream(lib.AsyncByteStream):
        async def __aiter__(self):
            yield b"data: {}\n\n"
            if failure:
                raise RuntimeError("stream broke")

        async def aclose(self):
            pass

    async def send(request):
        return lib.Response(200, stream=Stream())

    request = lib.Request("POST", "https://tokenjuggler.invalid/v1/responses",
                         json={"model": "m", "input": "hi", "stream": True, "max_output_tokens": 8})
    with tj.task("x", job_id="one-job"):
        response = await RoutingCore(tj, "m").route(lib, request, send)
    if failure:
        with pytest.raises(RuntimeError, match="stream broke"):
            await response.aread()
    else:
        await response.aread()
    await response.aclose()
    hold, _ = await tj.limiter.acquire([tj.registry.deployments["m@a"]], [Cost(1, 1)], task_id="x")
    assert hold
    await tj.limiter.settle(hold, actual=Cost(1, 1))
    (record,) = await tj.recent_calls()
    assert record["task_id"] == "x" and record["job_id"] == "one-job"
    assert record["outcome"] == ("stream_error" if failure else "ok")
    assert record["usage_estimated"] == "True"
    assert await tj.backend.observations("{tj}:runtime:calls") == []
    await tj.aclose()


async def test_native_sdk_stream_decoding_keeps_task_identity_and_slot(backend):
    import json

    from tests.test_adapters import OPENAI_OK
    from tokenjuggler.native import openai_client

    reg = make_registry(projects={"p": {"tasks": {"x": {"limits": {"max_concurrent": 1}}}}})
    tj = TokenJuggler(reg.config, backend=backend, environ=ENV, project="p")

    class Stream(httpx2.AsyncByteStream):
        async def __aiter__(self):
            event = {"type": "response.completed", "sequence_number": 1, "response": OPENAI_OK}
            yield ("event: response.completed\ndata: " + json.dumps(event) + "\n\n").encode()

        async def aclose(self):
            pass

    def send(request):
        return httpx2.Response(200, headers={"content-type": "text/event-stream"}, stream=Stream())

    sdk = openai_client(tj, "m", upstream=httpx2.MockTransport(send))
    with tj.task("x", job_id="sdk-job"):
        stream = await sdk.responses.create(model="m", input="hi", stream=True, max_output_tokens=8)
    hold, _ = await tj.limiter.acquire([tj.registry.deployments["m@b"]], [Cost(1, 1)], task_id="x")
    assert hold is None
    events = [event async for event in stream]
    assert events[0].type == "response.completed"
    hold, _ = await tj.limiter.acquire([tj.registry.deployments["m@b"]], [Cost(1, 1)], task_id="x")
    assert hold
    await tj.limiter.settle(hold, actual=Cost(1, 1))
    await stream.close()
    assert (await tj.recent_calls())[0]["job_id"] == "sdk-job"
    await sdk.close()
    await tj.aclose()


async def test_open_stream_renews_its_lease_and_shutdown_closes_it(backend):
    reg = make_registry(limits={"max_concurrent": 1},
                         deployments=[{"account": "a", "model_id": "x"}])
    tj = TokenJuggler(reg.config, backend=backend, environ=ENV)
    tj.limiter._lease_ms = 300

    class Stream(httpx.AsyncByteStream):
        async def __aiter__(self):
            yield b"data: {}\n\n"

        async def aclose(self):
            pass

    async def send(request):
        return httpx.Response(200, stream=Stream())

    request = httpx.Request("POST", "https://tokenjuggler.invalid/v1/responses",
                           json={"model": "m", "input": "hi", "stream": True, "max_output_tokens": 8})
    await RoutingCore(tj, "m").route(httpx, request, send)
    await asyncio.sleep(.45)  # Past the original expiry; renewals keep the slot.
    assert (await tj.limiter.acquire([tj.registry.deployments["m@a"]], [Cost(1, 1)]))[0] is None
    await tj.aclose()
    # Backend is in-process/fakeredis, so it remains inspectable after close.
    assert not tj._streams
    assert len(await tj.recent_calls()) == 1


async def test_failed_stream_renewal_closes_upstream_without_cancelling_its_caller(backend):
    reg = make_registry(limits={"max_concurrent": 1},
                         deployments=[{"account": "a", "model_id": "x"}])
    tj = TokenJuggler(reg.config, backend=backend, environ=ENV)
    tj.limiter._lease_ms = 150
    closed = asyncio.Event()

    class Stream(httpx.AsyncByteStream):
        async def __aiter__(self):
            yield b"data: {}\n\n"

        async def aclose(self):
            closed.set()

    async def send(request):
        return httpx.Response(200, stream=Stream())

    async def fail(*args):
        return False

    backend.renew = fail
    request = httpx.Request("POST", "https://tokenjuggler.invalid/v1/responses",
                           json={"model": "m", "input": "hi", "stream": True, "max_output_tokens": 8})
    await RoutingCore(tj, "m").route(httpx, request, send)
    await asyncio.wait_for(closed.wait(), 1)
    for _ in range(20):
        if not tj._streams:
            break
        await asyncio.sleep(.01)
    assert not tj._streams
    assert (await tj.recent_calls())[0]["outcome"] == "lease_lost"
    await tj.aclose()
