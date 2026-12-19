"""Gemini through the google-genai SDK - two wire APIs, three routes.

* Interactions API (Google's recommended surface since June 2026): AI Studio.
* generateContent: Vertex AI (Interactions isn't on Vertex yet) and the
  Databricks gateway, which proxies the generateContent protocol.

Gemini bills thinking as output but reports it separately from the answer,
so both are added together - otherwise usage never reconciles with the bill.
"""

from __future__ import annotations

from typing import Any

from tokenjuggler.adapters.base import (
    AdapterResult,
    b64,
    classify,
    reported_count,
    usage_result,
)
from tokenjuggler.estimate import output_cap
from tokenjuggler.registry import Deployment
from tokenjuggler.settings import Provider, WireApi
from tokenjuggler.types import Capability, Request, Text

_INTERACTION_CONTENT_TYPE = {
    Capability.IMAGE: "image",
    Capability.PDF: "document",
    Capability.AUDIO: "audio",
    Capability.VIDEO: "video",
}


def build_client(dep: Deployment, timeout_seconds: float, http_options_extra: dict | None = None):
    from google.genai import types

    options: dict[str, Any] = {
        "timeout": int(timeout_seconds * 1000),  # milliseconds
        # A single attempt for generateContent (the SDK floors attempts at 1).
        "retry_options": types.HttpRetryOptions(attempts=1),
    }
    options.update(http_options_extra or {})
    return disable_interactions_retries(_new_client(dep, options))


def disable_interactions_retries(client):
    """The Interactions sub-client retries 429s and 5xx on its own (floored
    at one retry, honouring Retry-After) - on a free-tier 429 that held a call
    for ~100s instead of failing over. No public option turns it off, so the
    generated client's retry config is replaced directly."""
    try:
        from google.genai._gaos.utils.retries import BackoffStrategy, RetryConfig

        no_retries = RetryConfig(
            "attempt-count-backoff", BackoffStrategy(1, 1, 1, 1), False, max_retries=0
        )
        # The interactions resource carries its own copy of the configuration.
        client.aio.interactions.sdk_configuration.retry_config = no_retries
        client.aio._nextgen_client.sdk_configuration.retry_config = no_retries
    except (ImportError, AttributeError) as exc:  # SDK internals moved
        import logging

        logging.getLogger("tokenjuggler.genai").warning(
            "could not disable Interactions SDK retries (%s); 429s may be retried", exc
        )
    return client


def _new_client(dep: Deployment, options: dict):
    from google import genai
    from google.genai import types

    if dep.base_url:
        options["base_url"] = dep.base_url
    if dep.provider is Provider.VERTEX:
        return genai.Client(
            vertexai=True,
            project=dep.credentials.project,
            location=dep.credentials.location,
            credentials=vertex_credentials(dep),
            http_options=types.HttpOptions(**options),
        )
    if dep.provider is Provider.DATABRICKS:
        # The gateway authenticates with a bearer header; the SDK still insists
        # on an api_key, so it gets a placeholder.
        options["headers"] = {"Authorization": f"Bearer {dep.credentials.bearer_token}"}
        return genai.Client(api_key="databricks", http_options=types.HttpOptions(**options))
    return genai.Client(api_key=dep.credentials.api_key, http_options=types.HttpOptions(**options))


VERTEX_SCOPES = ["https://www.googleapis.com/auth/cloud-platform"]


def vertex_credentials(dep: Deployment):
    """Service-account credentials when the account has a key, else None,
    which makes the SDK fall back to Application Default Credentials."""
    info = dep.credentials.service_account_info
    if not info:
        return None
    from google.oauth2 import service_account

    return service_account.Credentials.from_service_account_info(info, scopes=VERTEX_SCOPES)


class GenAIAdapter:
    def __init__(self, *, timeout_seconds: float):
        self._timeout = timeout_seconds
        self._clients: dict[int, tuple[Deployment, Any]] = {}

    def client(self, dep: Deployment) -> Any:
        deployment_key = id(dep)
        if deployment_key not in self._clients:
            self._clients[deployment_key] = (dep, build_client(dep, self._timeout))
        return self._clients[deployment_key][1]

    async def call(self, dep: Deployment, request: Request) -> AdapterResult:
        client = self.client(dep)
        try:
            if dep.api is WireApi.GENAI_INTERACTIONS:
                response = await client.aio.interactions.create(
                    **build_interaction(dep, request)
                )
                return parse_interaction(response)
            response = await client.aio.models.generate_content(
                **build_generate_content(dep, request)
            )
            return parse_generate_content(response)
        except Exception as error:
            raise classify(error, dep) from error

    async def close(self) -> None:
        for _, client in self._clients.values():
            await client.aio.aclose()
        self._clients.clear()


# -- Interactions API ---------------------------------------------------------


def build_interaction(dep: Deployment, request: Request) -> dict:
    items = []
    for part in request.parts:
        if isinstance(part, Text):
            items.append({"type": "text", "text": part.text})
        else:
            kind = _INTERACTION_CONTENT_TYPE.get(part.capability, "document")
            items.append({"type": kind, "data": b64(part.data), "mime_type": part.mime_type})
    generation: dict[str, Any] = {"max_output_tokens": output_cap(request, dep)}
    if request.thinking:
        generation["thinking_level"] = request.thinking
    kwargs: dict[str, Any] = {
        "model": dep.model_id,
        "input": items,
        "generation_config": generation,
        # Nothing depends on server-side history; don't keep a copy.
        "store": False,
    }
    if request.system:
        kwargs["system_instruction"] = request.system
    if (schema := request.json_schema()) is not None:
        kwargs["response_mime_type"] = "application/json"
        kwargs["response_format"] = {
            "type": "text", "mime_type": "application/json", "schema": schema,
        }
    kwargs.update(dep.extra_params)
    return kwargs


def parse_interaction(response: Any) -> AdapterResult:
    usage = getattr(response, "usage", None)
    thought = reported_count(usage, "total_thought_tokens") or 0
    output = reported_count(usage, "total_output_tokens")
    return usage_result(
        getattr(response, "output_text", "") or "",
        input_tokens=reported_count(usage, "total_input_tokens"),
        output_tokens=None if output is None else output + thought,
        reasoning_tokens=thought,
        cached_input_tokens=reported_count(usage, "total_cached_tokens") or 0,
        truncated=getattr(response, "status", None) in ("incomplete", "budget_exceeded"),
        raw=response,
    )


# -- generateContent ------------------------------------------------------------


def build_generate_content(dep: Deployment, request: Request) -> dict:
    from google.genai import types

    parts = []
    for part in request.parts:
        if isinstance(part, Text):
            parts.append(types.Part.from_text(text=part.text))
        else:
            parts.append(types.Part.from_bytes(data=part.data, mime_type=part.mime_type))
    config: dict[str, Any] = {
        "max_output_tokens": output_cap(request, dep),
        # No tools are ever passed; this also silences the SDK's AFC warning.
        "automatic_function_calling": types.AutomaticFunctionCallingConfig(disable=True),
    }
    if request.system:
        config["system_instruction"] = request.system
    if request.temperature is not None:
        config["temperature"] = request.temperature
    if request.thinking:
        config["thinking_config"] = types.ThinkingConfig(
            thinking_level=getattr(types.ThinkingLevel, request.thinking.upper())
        )
    if (schema := request.json_schema()) is not None:
        config["response_mime_type"] = "application/json"
        config["response_json_schema"] = schema
    config.update(dep.extra_params)
    return {
        "model": dep.model_id,
        "contents": [types.Content(role="user", parts=parts)],
        "config": types.GenerateContentConfig(**config),
    }


def parse_generate_content(response: Any) -> AdapterResult:
    usage = getattr(response, "usage_metadata", None)
    thought = reported_count(usage, "thoughts_token_count") or 0
    prompt = reported_count(usage, "prompt_token_count")
    output = reported_count(usage, "candidates_token_count")
    if output is not None:
        output += thought
    elif (total := reported_count(usage, "total_token_count")) is not None and prompt is not None \
            and total >= prompt:
        # candidates_token_count is absent on empty candidates; derive it from the total.
        output = total - prompt
    candidates = getattr(response, "candidates", None) or []
    finish = str(getattr(candidates[0], "finish_reason", "")) if candidates else ""
    return usage_result(
        getattr(response, "text", "") or "",
        input_tokens=prompt,
        output_tokens=output,
        reasoning_tokens=thought,
        cached_input_tokens=reported_count(usage, "cached_content_token_count") or 0,
        truncated="MAX_TOKENS" in finish.upper(),
        raw=response,
    )
