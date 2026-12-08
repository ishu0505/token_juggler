"""Expiring worker/call observations and coroutine-local workload context."""

from __future__ import annotations

import asyncio
import time
import uuid
from contextvars import ContextVar

from tokenjuggler.limiter.backend import RedisBackend
from tokenjuggler.utils.logger import get_logger

log = get_logger("tokenjuggler.runtime")
task_context: ContextVar[tuple[object, str | None, str | None] | None] = ContextVar(
    "tokenjuggler_task", default=None
)


class Runtime:
    def __init__(self, client):
        self.client = client
        self.instance_id = uuid.uuid4().hex
        self.calls: set[RuntimeCall] = set()

    def key(self, kind):
        return f"{{{self.client.config.namespace}}}:runtime:{kind}"

    async def write(self, key, member, data):
        try:
            await self.client.backend.observe(key, member, data)
        except Exception as exc:  # noqa: BLE001 - observations must not block generation
            log.warning("runtime observation unavailable: %s", type(exc).__name__)

    async def heartbeat(self):
        await self.write(self.key("workers"), self.instance_id, {
            "instance_id": self.instance_id, "project": self.client.project,
            "config_version": self.client.config_version, "last_seen": time.time(),
        })

    async def heartbeat_loop(self):
        while True:
            await self.heartbeat()
            await asyncio.sleep(10)

    async def start(self, model, task_id=None, job_id=None):
        if self.client._heartbeat_task is None and isinstance(self.client.backend, RedisBackend):
            await self.heartbeat()
            self.client._heartbeat_task = asyncio.create_task(self.heartbeat_loop())
        call = RuntimeCall(self, model, task_id, job_id)
        self.calls.add(call)
        await call.update("waiting")
        call.refresh = asyncio.create_task(call.refresh_loop())
        return call

    async def close(self):
        for call in list(self.calls):
            await call.close()
        await self.write(self.key("workers"), self.instance_id, None)


class RuntimeCall:
    def __init__(self, runtime, model, task_id, job_id):
        self.runtime = runtime
        self.id = uuid.uuid4().hex
        self.data = {"call_id": self.id, "instance_id": runtime.instance_id,
                     "project": runtime.client.project, "model": model,
                     "task_id": task_id, "job_id": job_id, "started_at": time.time()}
        self.refresh: asyncio.Task | None = None
        self.closed = False

    async def update(self, state, deployment=None, config_version=None):
        self.data.update(state=state, deployment=deployment,
                         config_version=self.runtime.client.config_version
                         if config_version is None else config_version)
        await self.runtime.write(self.runtime.key("calls"), self.id, self.data)

    async def refresh_loop(self):
        while True:
            await asyncio.sleep(10)
            await self.runtime.write(self.runtime.key("calls"), self.id, self.data)
            await self.runtime.heartbeat()

    async def close(self):
        if self.closed:
            return
        self.closed = True
        if self.refresh:
            self.refresh.cancel()
            await asyncio.gather(self.refresh, return_exceptions=True)
        await self.runtime.write(self.runtime.key("calls"), self.id, None)
        self.runtime.calls.discard(self)
