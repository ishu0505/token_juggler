"""Offline tests for Stage 1b (T-014) `zoom` EARLY 1-page table fan-out burst pacing."""

from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

import pytest

from tokenjuggler.settings import load_config

REPO_ROOT = Path(__file__).resolve().parents[1]
CONFIG_PATH = REPO_ROOT / "examples" / "docu_nom_nom_69.yaml"
SCRIPT_PATH = REPO_ROOT / "experiments" / "docu_nom_pilot_load.py"


def _load_script():
    if "docu_nom_pilot_load" in sys.modules:
        return sys.modules["docu_nom_pilot_load"]
    spec = importlib.util.spec_from_file_location("docu_nom_pilot_load", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_docu_nom_config_defines_otpm_and_concurrency_caps_for_zoom_early():
    config = load_config(CONFIG_PATH)
    assert "gpt-5.4" in config.models
    assert "gemini-3.7-flash" in config.models

    gemini_primary, gemini_backup = config.models["gemini-3.7-flash"].deployments
    assert gemini_primary.limits is not None
    assert gemini_primary.limits.output_tpm == 90_000
    assert gemini_primary.limits.max_concurrent == 12
    assert gemini_backup.limits is not None
    assert gemini_backup.limits.output_tpm == 180_000
    assert gemini_backup.limits.max_concurrent == 18


@pytest.mark.asyncio
async def test_zoom_early_burst_zero_unhandled_429s_across_backends(backend):
    script = _load_script()
    report = await script.run_zoom_early_burst(backend=backend, primary_429_rate=0.25, seed=42)

    outcomes = report["outcomes"]
    assert outcomes["failed_requests"] == 0
    assert outcomes["completed_requests"] == report["profile"]["total_requests"]
    assert outcomes["rate_limited_attempts"] >= 1
    assert outcomes["backup_routed"] >= 1
    assert outcomes["by_stage_ok"]["early_tables_1a"] == 31
    assert outcomes["by_stage_ok"]["early_tables_1b_reread"] == 2
    assert outcomes["by_stage_ok"]["discovery_extract"] == 30
    assert report["usage_and_cost"]["total_output_tokens"] > 0
    assert report["usage_and_cost"]["total_cost_usd"] > 0
    assert len(report["usage_and_cost"]["cost_by_job_usd"]) == 5


@pytest.mark.asyncio
async def test_zoom_early_otpm_saturation_fails_over_cleanly_across_backends(backend):
    script = _load_script()
    # Force primary Gemini OTPM saturation (8k cap vs ~30k reserved output tokens) with 0% HTTP 429s.
    report = await script.run_zoom_early_burst(
        backend=backend,
        primary_429_rate=0.0,
        seed=42,
        gemini_primary_otpm=8000,
    )
    outcomes = report["outcomes"]
    assert outcomes["failed_requests"] == 0
    assert outcomes["completed_requests"] == report["profile"]["total_requests"]
    assert outcomes["by_provider_ok"].get("google_ai_studio", 0) >= 15


@pytest.mark.asyncio
async def test_zoom_early_burst_is_deterministic_with_same_seed():
    script = _load_script()
    first = await script.run_zoom_early_burst(primary_429_rate=0.25, seed=42)
    second = await script.run_zoom_early_burst(primary_429_rate=0.25, seed=42)
    assert first["usage_and_cost"] == second["usage_and_cost"]
    assert first["outcomes"]["by_stage_ok"] == second["outcomes"]["by_stage_ok"]
    assert abs(
        sum(first["usage_and_cost"]["cost_by_job_usd"].values())
        - first["usage_and_cost"]["total_cost_usd"]
    ) <= 2e-6
