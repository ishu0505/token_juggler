"""Secret and endpoint resolution from environment variables or optional AWS SSM."""

from __future__ import annotations

import os
import time
from collections.abc import Callable, Mapping

SSM_PREFIX = "ssm://"

SsmFetcher = Callable[[str | None, str], str]


def is_ssm_ref(ref: str) -> bool:
    """Return True when a config reference uses the `ssm://` URI scheme."""
    return ref.startswith(SSM_PREFIX)


def parse_ssm_ref(ref: str) -> tuple[str | None, str]:
    """Parse `ssm:///path` or `ssm://<region>/path` into `(region, parameter_name)`."""
    if not is_ssm_ref(ref):
        raise ValueError(f"not an SSM reference: {ref!r}")
    rest = ref[len(SSM_PREFIX) :]
    if not rest or rest == "/":
        raise ValueError(f"empty SSM parameter path in {ref!r}")
    if rest.startswith("/"):
        return None, rest
    if "/" in rest:
        region, path = rest.split("/", 1)
        if not region or not path:
            raise ValueError(f"invalid SSM reference {ref!r}")
        return region, "/" + path
    return None, rest


def _fetch_ssm_parameter(region: str | None, name: str) -> str:
    try:
        import boto3
        from botocore.config import Config
        from botocore.exceptions import BotoCoreError, ClientError
    except ImportError as exc:
        raise RuntimeError(
            f"SSM reference for {name!r} requires boto3 (install boto3 to enable ssm:// resolution)"
        ) from exc
    try:
        client = boto3.client(
            "ssm", region_name=region,
            config=Config(connect_timeout=2, read_timeout=3, retries={"total_max_attempts": 2}),
        )
        response = client.get_parameter(Name=name, WithDecryption=True)
    except (BotoCoreError, ClientError, OSError) as exc:
        raise RuntimeError(f"SSM lookup failed ({type(exc).__name__})") from exc
    value = response.get("Parameter", {}).get("Value")
    if not value:
        raise RuntimeError(f"SSM parameter {name!r} returned an empty value")
    return str(value)


class SecretResolver:
    """Resolves plain env-var names and optional `ssm://` URIs with TTL caching."""

    def __init__(
        self,
        environ: Mapping[str, str] | None = None,
        *,
        ssm_fetcher: SsmFetcher | None = None,
        ttl_seconds: float = 300.0,
    ):
        self._env = os.environ if environ is None else environ
        self._ssm_fetcher = ssm_fetcher or _fetch_ssm_parameter
        self._ttl_seconds = ttl_seconds
        self._cache: dict[str, tuple[str, float]] = {}

    def resolve(self, ref: str) -> str | None:
        """Resolve a plain env var name or `ssm://` URI."""
        if not is_ssm_ref(ref):
            return self._env.get(ref)
        now = time.monotonic()
        cached = self._cache.get(ref)
        if cached is not None and now < cached[1]:
            return cached[0]
        region, name = parse_ssm_ref(ref)
        value = self._ssm_fetcher(region, name)
        if self._ttl_seconds > 0:
            self._cache[ref] = (value, time.monotonic() + self._ttl_seconds)
        return value

    def clear_cache(self) -> None:
        """Drop cached SSM values so the next reload fetches rotated secrets."""
        self._cache.clear()
