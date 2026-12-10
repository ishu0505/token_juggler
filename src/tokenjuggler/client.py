"""The public entry point.

    # Config from a local YAML file:
    tj = TokenJuggler.from_config("tokenjuggler.yaml", project="search-svc")
    # ...or from the central config an admin pushed to the shared Redis:
    tj = await TokenJuggler.connect("redis://quota-redis:6379/0", project="search-svc")

    r = await tj.generate("gpt-5.6-sol", [Text("Summarise"), File.from_path("a.pdf")])
    r.text, r.usage, r.cost_usd, r.deployment

One `TokenJuggler` per process is the intended shape: it owns the SDK clients,
their connection pools and the Redis connection.
"""

from __future__ import annotations

import asyncio
import threading
import time
from contextlib import contextmanager
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any, Self

from pydantic import BaseModel

from tokenjuggler.adapters import default_adapters
from tokenjuggler.central import CentralConfig, ConfigError
from tokenjuggler.limiter import (
    Backend,
    ConfigChanged,
    InProcessBackend,
    Limiter,
    RedisBackend,
)
from tokenjuggler.registry import Registry
from tokenjuggler.router import OnCall, Router
from tokenjuggler.runtime import Runtime, task_context
from tokenjuggler.secrets import SecretResolver, is_ssm_ref
from tokenjuggler.settings import Config, load_config, parse_config
from tokenjuggler.tracking import Tracker
from tokenjuggler.types import Part, Request, Response, Text, ThinkingLevel
from tokenjuggler.utils.logger import get_logger

log = get_logger("tokenjuggler")


class TokenJuggler:
    def __init__(
        self,
        config: Config,
        *,
        project: str | None = None,
        backend: Backend | None = None,
        adapters: dict | None = None,
        on_call: OnCall | None = None,
        environ: dict[str, str] | None = None,
        secret_resolver: SecretResolver | None = None,
    ):
        self.project = project
        self._environ = environ
        self._secret_resolver = secret_resolver
        self._on_call = on_call
        if backend is None:
            url = config.redis.resolve()
            if url:
                backend = RedisBackend.from_url(url)
            else:
                log.warning(
                    "no Redis configured - quotas are enforced PER PROCESS only. "
                    "Set REDIS_URL wherever more than one process shares an account."
                )
                backend = InProcessBackend()
        self.backend = backend
        self.adapters = adapters or default_adapters(
            timeout_seconds=config.defaults.request_timeout_seconds
        )
        self._native: list[Any] = []
        self._streams: set[Any] = set()
        self._central: CentralConfig | None = None
        self.config_version: int | None = None
        self._reload_lock = asyncio.Lock()
        self._refresh_task: asyncio.Task | None = None
        self._heartbeat_task: asyncio.Task | None = None
        self._apply_config(config)
        self.runtime = Runtime(self)

    def _build_registry(self, config: Config) -> Registry:
        if self._secret_resolver is not None:
            self._secret_resolver.clear_cache()
        return Registry(config, environ=self._environ, secret_resolver=self._secret_resolver)

    def _apply_config(
        self, config: Config, version: int | None = None, *, registry: Registry | None = None,
    ) -> None:
        """Swap configuration state while active requests retain their snapshots."""
        if registry is None:
            registry = self._build_registry(config)
        limiter = Limiter(registry, self.backend, project=self.project, config_version=version)
        tracker = Tracker(self.backend, config.namespace)
        router = Router(registry, limiter, self.adapters, tracker,
                        on_call=getattr(self, "router", None) and self.router.on_call
                        or self._on_call)
        for adapter in {id(a): a for a in self.adapters.values()}.values():
            # Credentials or endpoints may have changed; SDK clients are rebuilt lazily.
            if hasattr(adapter, "_clients"):
                adapter._clients = {}
            if hasattr(adapter, "_timeout"):
                adapter._timeout = config.defaults.request_timeout_seconds
        self.config, self.registry, self.limiter = config, registry, limiter
        self.tracker, self.router = tracker, router
        if self.project and self.project not in config.projects:
            log.info("project %r has no quota settings; it uses the shared quota", self.project)

    @classmethod
    def from_config(cls, path: str | Path, **kwargs) -> TokenJuggler:
        if not Path(path).exists():
            raise ConfigError(
                f"no config at {path}. Create one with `tokenjuggler init` (a starter file) "
                "or `tokenjuggler ui` (a web editor), or pass the right path."
            )
        return cls(load_config(path), **kwargs)

    @classmethod
    async def connect(
        cls,
        redis_url: str | None = None,
        *,
        namespace: str = "tj",
        project: str | None = None,
        refresh_seconds: float = 30.0,
        **kwargs,
    ) -> TokenJuggler:
        """Load the central config from the shared Redis and keep it current.

        Every `refresh_seconds` the version number is checked (one tiny Redis
        read); when an admin has pushed a new version, it is loaded and swapped
        in without a restart. A new version that fails validation is ignored
        and the running config kept. `refresh_seconds=0` disables idle polling; calls still check the version.
        """
        import os

        url = redis_url or os.environ.get("REDIS_URL")
        if not url:
            raise ConfigError("connect() needs a Redis URL (argument or REDIS_URL)")
        backend = kwargs.pop("backend", None) or RedisBackend.from_url(url)
        central = CentralConfig(backend._redis, namespace)
        fetched = await central.fetch()
        if fetched is None:
            raise ConfigError(
                f"no config has been pushed to namespace {namespace!r} on this Redis. "
                "An admin publishes one with: tokenjuggler config push tokenjuggler.yaml"
            )
        version, text = fetched
        config = parse_config(text)
        if config.namespace != namespace:
            raise ConfigError("central config belongs to a different namespace")
        if _uses_ssm(config):
            tj = await asyncio.to_thread(cls, config, project=project, backend=backend, **kwargs)
        else:
            tj = cls(config, project=project, backend=backend, **kwargs)
        tj._central, tj.config_version = central, version
        tj.limiter.config_version = version
        await tj.runtime.heartbeat()
        tj._heartbeat_task = asyncio.create_task(tj.runtime.heartbeat_loop())
        log.info("loaded central config v%d from namespace %r", version, namespace)
        if refresh_seconds > 0:
            tj._refresh_task = asyncio.create_task(tj._refresh_loop(refresh_seconds))
        return tj

    async def reload_config(self) -> bool:
        """Load the central config now if it changed. True when it did."""
        if self._central is None:
            return False
        if await self._central.version() == self.config_version:
            return False
        async with self._reload_lock:
            fetched = await self._central.fetch()
            if fetched is None or fetched[0] == self.config_version:
                return False
            version, text = fetched
            config = parse_config(text)
            if config.namespace != self._central.namespace:
                raise ConfigError(f"central config v{version} is for another namespace")
            registry = None
            if _uses_ssm(config):
                registry = await asyncio.to_thread(self._build_registry, config)
            self._apply_config(config, version=version, registry=registry)
            self.config_version = version
        await self.runtime.heartbeat()
        log.info("switched to central config v%d", version)
        return True

    async def _refresh_loop(self, every: float) -> None:
        while True:
            await asyncio.sleep(every)
            try:
                await self.reload_config()
            except Exception as exc:  # noqa: BLE001 - keep serving on the last good config
                log.error("central config reload failed, keeping v%s: %s",
                          self.config_version, exc)

    # -- unified interface ------------------------------------------------------

    @contextmanager
    def task(self, task_id: str, *, job_id: str | None = None):
        """Bind task/job identity to unified and native calls in this coroutine."""
        token = task_context.set((self, task_id, job_id))
        try:
            yield self
        finally:
            task_context.reset(token)

    def call_identity(self, task_id=None, job_id=None):
        context = task_context.get()
        if context is not None and context[0] is self:
            task_id = task_id if task_id is not None else context[1]
            job_id = job_id if job_id is not None else context[2]
        return task_id, job_id

    async def generate(
        self,
        model: str,
        parts: str | Part | list[Part],
        *,
        system: str | None = None,
        response_schema: type[BaseModel] | dict | None = None,
        max_output_tokens: int | None = None,
        thinking: ThinkingLevel | None = None,
        temperature: float | None = None,
        job_id: str | None = None,
        task_id: str | None = None,
        max_wait_seconds: float | None = None,
    ) -> Response:
        if isinstance(parts, str):
            parts = [Text(parts)]
        elif not isinstance(parts, list):
            parts = [parts]
        task_id, job_id = self.call_identity(task_id, job_id)
        # Reload before validating a task, including tasks newly added or paused.
        if self._central:
            await self.reload_config()
        self.limiter.task_policy(task_id)
        request = Request(
            model=model, parts=parts, system=system, response_schema=response_schema,
            max_output_tokens=max_output_tokens, thinking=thinking,
            temperature=temperature, job_id=job_id, task_id=task_id,
        )
        wait = self.config.defaults.max_wait_seconds if max_wait_seconds is None else max_wait_seconds
        deadline = time.monotonic() + wait
        request.runtime = await self.runtime.start(model, task_id, job_id)
        try:
            while True:
                try:
                    return await self.router.generate(request, max_wait_seconds=max(0, deadline-time.monotonic()))
                except ConfigChanged:
                    await self.reload_config()
                    self.limiter.task_policy(task_id)
                    await request.runtime.update("waiting")
        finally:
            await asyncio.shield(request.runtime.close())

    def generate_sync(self, model: str, parts, **kwargs) -> Response:
        """Blocking wrapper for scripts. Runs on a private event loop thread so
        it also works when called from inside another running loop."""
        return _run_sync(self.generate(model, parts, **kwargs))

    # -- native SDK clients -------------------------------------------------------

    def openai(self, model: str | None = None):
        """An `openai.AsyncOpenAI` whose traffic is limited, tracked and
        failed over across every Responses-API deployment."""
        from tokenjuggler.native import openai_client

        return self._keep(openai_client(self, model))

    def genai(self, model: str | None = None):
        """A `google.genai.Client` routed the same way. Use `.aio`."""
        from tokenjuggler.native import genai_client

        return self._keep(genai_client(self, model))

    def anthropic(self, model: str | None = None):
        """An `anthropic.AsyncAnthropic` routed the same way."""
        from tokenjuggler.native import anthropic_client

        return self._keep(anthropic_client(self, model))

    def _keep(self, client):
        self._native.append(client)
        return client

    # -- reporting ------------------------------------------------------------------

    async def usage(
        self,
        *,
        project: str | None = None,
        all_projects: bool = False,
        since: datetime | timedelta = timedelta(hours=24),
        granularity: str = "hour",
        by_task: bool = False,
    ) -> list[dict]:
        """Requests, tokens and cost per deployment. Defaults to this client's
        project; pass `all_projects=True` for everyone on this Redis."""
        scope = None if all_projects else (project or self.project or "-")
        rows = await self.tracker.usage(project=scope, since=since, granularity=granularity,
                                        by_task=by_task)
        return rows

    async def recent_calls(self, count: int = 50) -> list[dict[str, str]]:
        return await self.tracker.recent_calls(count)

    # -- lifecycle ---------------------------------------------------------------------

    async def aclose(self) -> None:
        tasks = [t for t in [self._refresh_task, self._heartbeat_task] if t]
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        for stream in list(self._streams):
            await stream.aclose()
        # Closing native clients closes any outstanding response streams first.
        for client in self._native:
            if hasattr(client, "aio"):
                await client.aio.aclose()
                client.close()
            elif hasattr(client, "aclose"):
                await client.aclose()
            elif hasattr(client, "close"):
                result = client.close()
                if asyncio.iscoroutine(result):
                    await result
        await self.runtime.close()
        for adapter in {id(a): a for a in self.adapters.values()}.values():
            await adapter.close()
        await self.backend.close()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *exc) -> None:
        await self.aclose()


_loop: asyncio.AbstractEventLoop | None = None
_loop_lock = threading.Lock()


def _uses_ssm(config: Config) -> bool:
    return any(
        field.endswith("_env") and isinstance(value, str) and is_ssm_ref(value)
        for account in config.accounts.values()
        for field, value in account.model_dump(exclude_none=True).items()
    )


def _run_sync(coro):
    global _loop
    with _loop_lock:
        if _loop is None:
            _loop = asyncio.new_event_loop()
            threading.Thread(target=_loop.run_forever, daemon=True, name="tokenjuggler").start()
    return asyncio.run_coroutine_threadsafe(coro, _loop).result()
