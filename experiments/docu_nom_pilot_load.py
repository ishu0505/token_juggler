"""Repeatable load tests for Docu Nom Nom extraction traffic through TokenJuggler.

Profiles:
- `pilot`: G-002 baseline 5-document extraction burst (30 structured calls) across
  primary (`databricks`) and backup (`openai`) with injected HTTP 429s.
- `zoom-early` (Stage 1b / T-014): Models `zoom` Stage 1 `tables=pdf_1page`
  parallel 1-page direct-PDF fan-out (`calls_at_once=12`) + targeted 2-page split
  re-reads (`1B`) overlapping `discovery` + `extract`, tracking OTPM saturation
  failover, 429 failover, p95 latency, and per-job cost delta against `pilot`.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import math
import random
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from tokenjuggler import TokenJuggler
from tokenjuggler.adapters.base import AdapterResult, RateLimited
from tokenjuggler.limiter import InProcessBackend
from tokenjuggler.settings import Limits, Price, WireApi, load_config
from tokenjuggler.types import Usage

REPO_ROOT = Path(__file__).resolve().parents[1]
CONFIG_PATH = REPO_ROOT / "examples" / "docu_nom_nom_69.yaml"
DEFAULT_PILOT_OUT = REPO_ROOT / "experiments" / "results" / "docu_nom_pilot_load_20261215.json"
DEFAULT_ZOOM_OUT = REPO_ROOT / "experiments" / "results" / "zoom_early_burst_20261216.json"

PILOT_DOCS = [
    "invoice_sample.pdf",
    "hey_sample_1.pdf",
    "heinaman_estee.pdf",
    "pwc_inv_1.pdf",
    "new_samples_5.pdf",
]
CALLS_PER_DOC = 6
SEED = 42
PRIMARY_429_RATE = 0.25

# Stage 1 (`zoom` `tables=pdf_1page`) candidate page counts and targeted 1B split re-reads per doc.
# `heinaman_estee.pdf` (16 table pages + 1 split re-read = 17 calls) exercises `EARLY_CALLS_AT_ONCE = 12`.
ZOOM_EARLY_DOC_SPEC: dict[str, tuple[int, int]] = {
    "invoice_sample.pdf": (2, 0),
    "hey_sample_1.pdf": (4, 0),
    "heinaman_estee.pdf": (16, 1),
    "pwc_inv_1.pdf": (3, 0),
    "new_samples_5.pdf": (6, 1),
}
EARLY_CALLS_AT_ONCE = 12


@dataclass(frozen=True)
class _BurstCall:
    doc_name: str
    stage: str
    model: str
    max_output_tokens: int
    prompt: str


class _ConcurrencyTracker:
    """Shared true simultaneous in-flight counter across adapters."""

    def __init__(self) -> None:
        self.in_flight = 0
        self.peak_in_flight = 0

    def enter(self) -> None:
        self.in_flight += 1
        self.peak_in_flight = max(self.peak_in_flight, self.in_flight)

    def exit(self) -> None:
        self.in_flight -= 1


def percentile(values: list[float], pct: float) -> float:
    """Return the linear-interpolated percentile from a non-empty list."""
    if not values:
        return 0.0
    ordered = sorted(values)
    rank = (len(ordered) - 1) * (pct / 100.0)
    low = math.floor(rank)
    high = math.ceil(rank)
    if low == high:
        return round(ordered[low], 3)
    weight = rank - low
    return round(ordered[low] * (1.0 - weight) + ordered[high] * weight, 3)


def _deterministic_rng(seed: int, key: str) -> random.Random:
    digest = hashlib.sha256(f"{seed}:{key}".encode()).digest()
    return random.Random(int.from_bytes(digest[:8], "big"))


class SimulatedExtractionAdapter:
    """Deterministic mock adapter that injects 429s on the primary account."""

    def __init__(
        self,
        *,
        seed: int,
        primary_429_rate: float,
        input_range: tuple[int, int] = (900, 1800),
        output_range: tuple[int, int] = (180, 420),
        tracker: _ConcurrencyTracker | None = None,
    ) -> None:
        self._seed = seed
        self._primary_429_rate = primary_429_rate
        self._input_range = input_range
        self._output_range = output_range
        self._tracker = tracker or _ConcurrencyTracker()

    @property
    def peak_in_flight(self) -> int:
        return self._tracker.peak_in_flight

    async def call(self, deployment: Any, request: Any) -> AdapterResult:
        # Draw all random values deterministically before awaiting so scheduling jitter cannot change results.
        call_key = f"{deployment.id}:{getattr(request, 'job_id', '')}:{getattr(request, 'parts', '')}"
        rng = _deterministic_rng(self._seed, call_key)
        delay_s = rng.uniform(0.012, 0.032)
        should_429 = deployment.account == "databricks" and rng.random() < self._primary_429_rate
        input_tokens = rng.randint(*self._input_range)
        output_tokens = rng.randint(*self._output_range)

        self._tracker.enter()
        try:
            await asyncio.sleep(delay_s)
            if should_429:
                raise RateLimited("simulated upstream 429", retry_after=1)
            return AdapterResult(
                text='{"status":"ok"}',
                usage=Usage(input_tokens=input_tokens, output_tokens=output_tokens),
            )
        finally:
            self._tracker.exit()

    async def close(self) -> None:
        return None


def _summarize_records(
    records: list[Any],
    *,
    errors: list[str],
    e2e_latencies_ms: list[float],
    wall_ms: float,
    peak_in_flight: int,
) -> dict[str, Any]:
    ok_records = [r for r in records if r.outcome == "ok"]
    rate_limited_records = [r for r in records if r.outcome == "rate_limited"]
    by_provider: dict[str, int] = {}
    raw_job_cost: dict[str, float] = {}
    overhead_samples_ms: list[float] = []
    total_input = 0
    total_output = 0
    total_cost = 0.0

    for rec in ok_records:
        by_provider[rec.provider] = by_provider.get(rec.provider, 0) + 1
        overhead_samples_ms.append(rec.overhead_ms)
        job_key = rec.job_id or "unknown"
        call_cost = rec.cost_usd or 0.0
        raw_job_cost[job_key] = raw_job_cost.get(job_key, 0.0) + call_cost
        if rec.usage:
            total_input += rec.usage.input_tokens
            total_output += rec.usage.output_tokens
        total_cost += call_cost

    backup_routed = sum(count for prov, count in by_provider.items() if prov != "databricks")
    by_job_cost = {job_key: round(cost, 6) for job_key, cost in raw_job_cost.items()}

    return {
        "outcomes": {
            "completed_requests": len(ok_records),
            "failed_requests": len(errors),
            "rate_limited_attempts": len(rate_limited_records),
            "backup_routed": backup_routed,
            "by_provider_ok": by_provider,
        },
        "latency_ms": {
            "wall_total_ms": round(wall_ms, 2),
            "p50_ms": percentile(e2e_latencies_ms, 50),
            "p95_ms": percentile(e2e_latencies_ms, 95),
            "p99_ms": percentile(e2e_latencies_ms, 99),
            "router_overhead_p95_ms": percentile(overhead_samples_ms, 95),
            "peak_in_flight": peak_in_flight,
        },
        "usage_and_cost": {
            "total_input_tokens": total_input,
            "total_output_tokens": total_output,
            "total_cost_usd": round(total_cost, 6),
            "cost_by_job_usd": by_job_cost,
        },
        "errors": errors,
    }


async def run_pilot(*, backend: Any | None = None) -> dict[str, Any]:
    """Execute the G-002 5-doc baseline burst load test and return structured telemetry."""
    config = load_config(CONFIG_PATH)
    model_cfg = config.models["gpt-5.4"]
    model_cfg.price = Price(input_per_mtok=2.5, output_per_mtok=10.0)
    model_cfg.deployments[0].limits = Limits(rps=40, max_concurrent=6)
    model_cfg.deployments[1].limits = Limits(rps=60, max_concurrent=10)

    tracker = _ConcurrencyTracker()
    adapter = SimulatedExtractionAdapter(seed=SEED, primary_429_rate=PRIMARY_429_RATE, tracker=tracker)
    records: list[Any] = []
    client = TokenJuggler(
        config,
        project="docu_nom_nom_69",
        backend=backend or InProcessBackend(),
        adapters={WireApi.OPENAI_RESPONSES: adapter},
        on_call=records.append,
        environ={
            "OPENAI_API_KEY": "pilot-fixture",
            "DATABRICKS_TOKEN": "pilot-fixture",
            "DATABRICKS_HOST": "https://fixture.invalid",
            "GOOGLE_API_KEY": "pilot-fixture",
        },
    )

    e2e_latencies_ms: list[float] = []
    errors: list[str] = []

    async def one_call(doc_name: str, step_idx: int) -> None:
        started = time.perf_counter()
        try:
            await client.generate(
                "gpt-5.4",
                f"Extract fields for {doc_name} stage {step_idx}",
                job_id=f"pilot-{doc_name}",
                max_output_tokens=512,
            )
        except Exception as exc:  # noqa: BLE001
            errors.append(f"{doc_name}#{step_idx}: {exc}")
        finally:
            e2e_latencies_ms.append((time.perf_counter() - started) * 1000.0)

    wall_start = time.perf_counter()
    try:
        tasks = [
            one_call(doc_name, step_idx)
            for doc_name in PILOT_DOCS
            for step_idx in range(CALLS_PER_DOC)
        ]
        await asyncio.gather(*tasks)
    finally:
        await client.aclose()
    wall_ms = (time.perf_counter() - wall_start) * 1000.0

    summary = _summarize_records(
        records,
        errors=errors,
        e2e_latencies_ms=e2e_latencies_ms,
        wall_ms=wall_ms,
        peak_in_flight=tracker.peak_in_flight,
    )
    return {
        "profile": {
            "name": "pilot",
            "docs": len(PILOT_DOCS),
            "calls_per_doc": CALLS_PER_DOC,
            "total_requests": len(PILOT_DOCS) * CALLS_PER_DOC,
            "seed": SEED,
            "primary_429_rate": PRIMARY_429_RATE,
            "primary_limits": {"rps": 40, "max_concurrent": 6},
            "backup_limits": {"rps": 60, "max_concurrent": 10},
        },
        **summary,
    }


def _zoom_early_calls() -> list[_BurstCall]:
    """Build the overlapping EARLY 1-page tables + targeted 1B re-read + discovery/extract calls."""
    calls: list[_BurstCall] = []
    for doc_name in PILOT_DOCS:
        table_pages, split_rereads = ZOOM_EARLY_DOC_SPEC[doc_name]
        for page_num in range(1, table_pages + 1):
            calls.append(_BurstCall(
                doc_name=doc_name,
                stage="early_tables_1a",
                model="gemini-3.7-flash",
                max_output_tokens=900,
                prompt=f"Extract compact array-of-arrays tables from {doc_name} page {page_num}",
            ))
        for split_idx in range(split_rereads):
            calls.append(_BurstCall(
                doc_name=doc_name,
                stage="early_tables_1b_reread",
                model="gemini-3.7-flash",
                max_output_tokens=1200,
                prompt=f"Targeted 2-page split re-read for {doc_name} boundary {split_idx + 1}",
            ))
        for step_idx in range(CALLS_PER_DOC):
            calls.append(_BurstCall(
                doc_name=doc_name,
                stage="discovery_extract",
                model="gpt-5.4",
                max_output_tokens=512,
                prompt=f"Discovery/extract for {doc_name} stage {step_idx}",
            ))
    return calls


async def run_zoom_early_burst(
    *,
    backend: Any | None = None,
    primary_429_rate: float = PRIMARY_429_RATE,
    seed: int = SEED,
    gemini_primary_otpm: int | None = None,
) -> dict[str, Any]:
    """Simulate Stage 1 `zoom` EARLY 1-page table fan-out overlapping discovery + extract."""
    config = load_config(CONFIG_PATH)
    if gemini_primary_otpm is not None:
        config.models["gemini-3.7-flash"].deployments[0].limits = (
            config.models["gemini-3.7-flash"].deployments[0].limits.model_copy(
                update={"output_tpm": gemini_primary_otpm}
            )
        )

    tracker = _ConcurrencyTracker()
    extract_adapter = SimulatedExtractionAdapter(
        seed=seed,
        primary_429_rate=primary_429_rate,
        input_range=(900, 1800),
        output_range=(180, 420),
        tracker=tracker,
    )
    table_adapter = SimulatedExtractionAdapter(
        seed=seed + 1,
        primary_429_rate=primary_429_rate,
        input_range=(1400, 2600),
        output_range=(280, 760),
        tracker=tracker,
    )
    records: list[Any] = []
    client = TokenJuggler(
        config,
        project="docu_nom_nom_69",
        backend=backend or InProcessBackend(),
        adapters={
            WireApi.OPENAI_RESPONSES: extract_adapter,
            WireApi.GENAI_GENERATE_CONTENT: table_adapter,
        },
        on_call=records.append,
        environ={
            "OPENAI_API_KEY": "pilot-fixture",
            "DATABRICKS_TOKEN": "pilot-fixture",
            "DATABRICKS_HOST": "https://fixture.invalid",
            "GOOGLE_API_KEY": "pilot-fixture",
        },
    )

    burst_calls = _zoom_early_calls()
    e2e_latencies_ms: list[float] = []
    errors: list[str] = []
    stage_counts: dict[str, int] = {}
    doc_gates = {doc: asyncio.Semaphore(EARLY_CALLS_AT_ONCE) for doc in PILOT_DOCS}

    async def execute_one(call: _BurstCall) -> None:
        started = time.perf_counter()
        try:
            if call.stage.startswith("early_tables"):
                async with doc_gates[call.doc_name]:
                    await client.generate(
                        call.model,
                        call.prompt,
                        job_id=f"zoom-{call.doc_name}",
                        max_output_tokens=call.max_output_tokens,
                    )
            else:
                await client.generate(
                    call.model,
                    call.prompt,
                    job_id=f"zoom-{call.doc_name}",
                    max_output_tokens=call.max_output_tokens,
                )
            stage_counts[call.stage] = stage_counts.get(call.stage, 0) + 1
        except Exception as exc:  # noqa: BLE001
            errors.append(f"{call.doc_name}/{call.stage}: {exc}")
        finally:
            e2e_latencies_ms.append((time.perf_counter() - started) * 1000.0)

    wall_start = time.perf_counter()
    try:
        await asyncio.gather(*(execute_one(call) for call in burst_calls))
    finally:
        await client.aclose()
    wall_ms = (time.perf_counter() - wall_start) * 1000.0

    summary = _summarize_records(
        records,
        errors=errors,
        e2e_latencies_ms=e2e_latencies_ms,
        wall_ms=wall_ms,
        peak_in_flight=tracker.peak_in_flight,
    )
    summary["outcomes"]["by_stage_ok"] = stage_counts
    return {
        "profile": {
            "name": "zoom-early",
            "docs": len(PILOT_DOCS),
            "early_calls_at_once": EARLY_CALLS_AT_ONCE,
            "total_requests": len(burst_calls),
            "seed": seed,
            "primary_429_rate": primary_429_rate,
            "gpt_limits": {
                "primary": config.models["gpt-5.4"].deployments[0].limits.model_dump(exclude_none=True),
                "backup": config.models["gpt-5.4"].deployments[1].limits.model_dump(exclude_none=True),
            },
            "gemini_limits": {
                "primary": config.models["gemini-3.7-flash"].deployments[0].limits.model_dump(exclude_none=True),
                "backup": config.models["gemini-3.7-flash"].deployments[1].limits.model_dump(exclude_none=True),
            },
        },
        **summary,
    }


def _profile_failed(report: dict[str, Any]) -> bool:
    outcomes = report["outcomes"]
    expected = report["profile"]["total_requests"]
    return outcomes["failed_requests"] > 0 or outcomes["completed_requests"] != expected


def main() -> None:
    parser = argparse.ArgumentParser(description="Run Docu Nom Nom TokenJuggler burst load profiles.")
    parser.add_argument("--profile", choices=["pilot", "zoom-early", "both"], default="zoom-early")
    parser.add_argument("--out", type=Path, default=None)
    parser.add_argument("--assert-zero-failures", action="store_true")
    args = parser.parse_args()

    if args.profile == "pilot":
        report = asyncio.run(run_pilot())
        out_path = args.out or DEFAULT_PILOT_OUT
        any_failed = _profile_failed(report)
    elif args.profile == "zoom-early":
        report = asyncio.run(run_zoom_early_burst())
        out_path = args.out or DEFAULT_ZOOM_OUT
        any_failed = _profile_failed(report)
    else:
        pilot_report = asyncio.run(run_pilot())
        zoom_report = asyncio.run(run_zoom_early_burst())
        otpm_probe = asyncio.run(
            run_zoom_early_burst(primary_429_rate=0.0, gemini_primary_otpm=8000)
        )
        pilot_cost = pilot_report["usage_and_cost"]["total_cost_usd"]
        zoom_cost = zoom_report["usage_and_cost"]["total_cost_usd"]
        report = {
            "pilot": pilot_report,
            "zoom_early": zoom_report,
            "zoom_early_otpm_saturation": otpm_probe,
            "cost_delta_usd": round(zoom_cost - pilot_cost, 6),
        }
        out_path = args.out or DEFAULT_ZOOM_OUT
        any_failed = (
            _profile_failed(pilot_report)
            or _profile_failed(zoom_report)
            or _profile_failed(otpm_probe)
        )

    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, indent=2))
    if args.assert_zero_failures and any_failed:
        sys.exit(1)


if __name__ == "__main__":
    main()
