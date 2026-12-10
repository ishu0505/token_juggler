"""Tests for base_url_env, pluggable SSM secret resolution, Admin UI status, and CLI --json."""

from __future__ import annotations

import json
from pathlib import Path

import pytest
from pydantic import ValidationError

from tokenjuggler.cli import main as cli_main
from tokenjuggler.client import TokenJuggler
from tokenjuggler.registry import Registry
from tokenjuggler.secrets import SecretResolver, parse_ssm_ref
from tokenjuggler.settings import parse_config
from tokenjuggler.ui.server import analyze

BASE_YAML = """
namespace: test-ssm
accounts:
  openai_main:
    provider: openai
    api_key_env: {api_key_env}
    {url_line}
models:
  gpt-test:
    family: gpt
    deployments:
      - account: openai_main
        model_id: gpt-4o-mini
        limits:
          rpm: 100
          tpm: 100000
projects:
  app:
    deployments:
      "gpt-test@openai_main":
        reserve: 0.4
        cap: 0.8
"""


def test_parse_ssm_ref_variants() -> None:
    assert parse_ssm_ref("ssm:///prod/llm/openai-key") == (None, "/prod/llm/openai-key")
    assert parse_ssm_ref("ssm://ap-southeast-1/prod/llm/openai-key") == (
        "ap-southeast-1",
        "/prod/llm/openai-key",
    )
    assert parse_ssm_ref("ssm://my-key") == (None, "my-key")
    for bad in ("not-ssm", "ssm://", "ssm:///"):
        with pytest.raises(ValueError):
            parse_ssm_ref(bad)


def test_account_rejects_both_base_url_and_base_url_env() -> None:
    yaml_text = BASE_YAML.format(
        api_key_env="OPENAI_API_KEY",
        url_line="base_url: https://a.example/v1\n    base_url_env: OPENAI_BASE_URL",
    )
    with pytest.raises(ValidationError, match="not both"):
        parse_config(yaml_text)


def test_registry_resolves_base_url_env_from_environ() -> None:
    cfg = parse_config(
        BASE_YAML.format(
            api_key_env="OPENAI_API_KEY",
            url_line="base_url_env: OPENAI_BASE_URL",
        )
    )
    reg = Registry(
        cfg,
        environ={
            "OPENAI_API_KEY": "sk-test",
            "OPENAI_BASE_URL": "https://proxy.example/v1/",
        },
    )
    dep = reg.deployments["gpt-test@openai_main"]
    assert dep.base_url == "https://proxy.example/v1"
    assert dep.credentials.api_key == "sk-test"


def test_ssm_resolver_caches_and_rotates_on_config_reload() -> None:
    calls: list[tuple[str | None, str]] = []
    store = {
        (None, "/prod/llm/openai-key"): "sk-v1",
        ("ap-southeast-1", "/prod/llm/openai-url"): "https://v1.example/v1/",
    }

    def fake_fetcher(region: str | None, name: str) -> str:
        calls.append((region, name))
        return store[(region, name)]

    cfg = parse_config(
        BASE_YAML.format(
            api_key_env="ssm:///prod/llm/openai-key",
            url_line="base_url_env: ssm://ap-southeast-1/prod/llm/openai-url",
        )
    )
    resolver = SecretResolver({}, ssm_fetcher=fake_fetcher, ttl_seconds=300.0)
    tj = TokenJuggler(cfg, environ={}, secret_resolver=resolver)
    dep = tj.registry.deployments["gpt-test@openai_main"]
    assert dep.credentials.api_key == "sk-v1"
    assert dep.base_url == "https://v1.example/v1"
    assert len(calls) == 2

    # Second resolve hits TTL cache.
    assert resolver.resolve("ssm:///prod/llm/openai-key") == "sk-v1"
    assert len(calls) == 2

    # Rotate in SSM and reload config -> cache clears and picks up rotated values.
    store[(None, "/prod/llm/openai-key")] = "sk-v2"
    store[("ap-southeast-1", "/prod/llm/openai-url")] = "https://v2.example/v1"
    tj._apply_config(cfg, version=2)
    dep2 = tj.registry.deployments["gpt-test@openai_main"]
    assert dep2.credentials.api_key == "sk-v2"
    assert dep2.base_url == "https://v2.example/v1"
    assert len(calls) == 4


def test_ui_analyze_reports_env_and_ssm_without_leaking_values() -> None:
    raw = {
        "namespace": "ui-test",
        "accounts": {
            "openai_env": {
                "provider": "openai",
                "api_key_env": "OPENAI_API_KEY",
                "base_url_env": "OPENAI_BASE_URL",
            },
            "openai_ssm": {
                "provider": "openai",
                "api_key_env": "ssm:///prod/openai-key",
            },
        },
        "models": {
            "gpt-test": {
                "family": "gpt",
                "deployments": [
                    {"account": "openai_env", "model_id": "gpt-4o-mini", "limits": {"rpm": 10}}
                ],
            }
        },
    }
    report = analyze(
        raw,
        environ={"OPENAI_API_KEY": "super-secret-value", "OPENAI_BASE_URL": "https://u.example/v1"},
    )
    assert report["ok"] is True
    assert report["env"]["openai_env"]["api_key_env"] == {
        "var": "OPENAI_API_KEY",
        "set": True,
    }
    assert report["env"]["openai_env"]["base_url_env"] == {
        "var": "OPENAI_BASE_URL",
        "set": True,
    }
    assert report["env"]["openai_ssm"]["api_key_env"]["kind"] == "ssm"
    assert "super-secret-value" not in json.dumps(report)


def test_cli_check_and_projects_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    cfg_file = tmp_path / "tokenjuggler.yaml"
    cfg_file.write_text(
        BASE_YAML.format(
            api_key_env="OPENAI_API_KEY",
            url_line="base_url_env: OPENAI_BASE_URL",
        )
    )
    monkeypatch.setenv("OPENAI_API_KEY", "sk-cli-test")
    monkeypatch.setenv("OPENAI_BASE_URL", "https://cli.example/v1")

    with pytest.raises(SystemExit) as exc:
        cli_main(["--config", str(cfg_file), "check", "--json"])
    assert exc.value.code == 0
    check_out = json.loads(capsys.readouterr().out)
    assert check_out["namespace"] == "test-ssm"
    assert check_out["routable"][0]["id"] == "gpt-test@openai_main"
    assert check_out["routable"][0]["base_url"] == "https://cli.example/v1"
    assert check_out["unavailable"] == {}

    with pytest.raises(SystemExit) as exc:
        cli_main(["--config", str(cfg_file), "projects", "--json"])
    assert exc.value.code == 0
    proj_out = json.loads(capsys.readouterr().out)
    assert proj_out["namespace"] == "test-ssm"
    assert proj_out["deployments"][0]["projects"][0]["project"] == "app"
