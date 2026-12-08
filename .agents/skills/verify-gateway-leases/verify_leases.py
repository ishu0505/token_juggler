"""Formal verification for tokenjuggler-gateway lease protocol and quota math.

Run with:
  uv run --with z3-solver python .agents/skills/verify-gateway-leases/verify_leases.py
  uv run --with z3-solver python .agents/skills/verify-gateway-leases/verify_leases.py --mutate

Part A: Exhaustive BFS state-space model check of the exact atomic steps in:
  - gateway/src/limiter.rs (acquire + timeout rollback)
  - gateway/src/proxy.rs (StreamGuard AtomicBool + Drop + renew)
  - src/tokenjuggler/limiter/lua/{acquire,settle,renew}.lua

Part B: Z3 SMT verification of quota & cost invariants in:
  - gateway/src/tracking.rs (cost_usd)
  - gateway/src/limiter.rs (scope_buckets sliding window bound)
"""

from __future__ import annotations

import sys
from collections import deque
from dataclasses import dataclass

import z3


# =============================================================================
# Part A: Exhaustive BFS State-Space Check (N=2 requests, max_concurrent=1)
# =============================================================================
#
# Worker states per request_id (0, 1):
#   IDLE          -> not started
#   WAIT_ACQ      -> acquire.lua in flight on Redis
#   TIMED_OUT     -> client timed out; spawned rollback settle.lua (not yet run)
#   ROLLBACK_DONE -> rollback settle.lua ran on Redis
#   STREAMING     -> acquire succeeded; SSE stream active (StreamGuard armed)
#   DONE          -> stream finished/dropped and settled normally
#
# Network / Redis atomic messages in flight:
#   acq_pending[i]: bool  (acquire.lua queued/in-flight for req i)
#   rb_pending[i]:  bool  (rollback settle.lua queued/in-flight for req i)
#   st_pending[i]:  bool  (normal stream settle.lua queued/in-flight for req i)
#
# Redis state:
#   conc: frozenset of req_ids currently in {ns}:conc:<dep> ZSET
#   done: frozenset of req_ids present in {ns}:done:<req_id>
#   settle_count: tuple[int, int]  (how many times usage was settled for req i)


@dataclass(frozen=True)
class State:
    w: tuple[str, str]
    acq_pending: tuple[bool, bool]
    rb_pending: tuple[bool, bool]
    st_pending: tuple[bool, bool]
    conc: frozenset[int]
    done: frozenset[int]
    settle_count: tuple[int, int]


def step_all(s: State, *, mutate_drop_done_guard: bool = False) -> list[tuple[str, State]]:
    """Return all (action_label, next_state) transitions faithful to gateway code."""
    out: list[tuple[str, State]] = []
    max_concurrent = 1

    for i in (0, 1):
        wi = s.w[i]

        # 1. Start request: send acquire.lua (limiter.rs:287)
        if wi == "IDLE":
            nw = list(s.w); nw[i] = "WAIT_ACQ"
            na = list(s.acq_pending); na[i] = True
            out.append((f"req{i}: send acquire.lua", State(tuple(nw), tuple(na), s.rb_pending, s.st_pending, s.conc, s.done, s.settle_count)))

        # 2. Client timeout on acquire.lua -> spawn rollback settle.lua (limiter.rs:292-304)
        if wi == "WAIT_ACQ":
            nw = list(s.w); nw[i] = "TIMED_OUT"
            nr = list(s.rb_pending); nr[i] = True
            # Note: acq_pending[i] REMAINS True because Redis may still execute the queued script!
            out.append((f"req{i}: client timeout -> spawn rollback settle.lua", State(tuple(nw), s.acq_pending, tuple(nr), s.st_pending, s.conc, s.done, s.settle_count)))

        # 3. Redis executes acquire.lua atomically (acquire.lua:10-12,69,91-94)
        # Fixed acquire.lua checks `{ns}:settled:<req_id>` (spec.done) before admitting!
        if s.acq_pending[i]:
            na = list(s.acq_pending); na[i] = False
            if (not mutate_drop_done_guard) and (i in s.done):
                out.append((f"redis: exec acquire.lua(req{i}) -> ABORTED(done)", State(s.w, tuple(na), s.rb_pending, s.st_pending, s.conc, s.done, s.settle_count)))
            elif len(s.conc) < max_concurrent:
                new_conc = s.conc | {i}
                nw = list(s.w)
                if wi == "WAIT_ACQ":
                    nw[i] = "STREAMING"
                out.append((f"redis: exec acquire.lua(req{i}) -> ADMITTED", State(tuple(nw), tuple(na), s.rb_pending, s.st_pending, new_conc, s.done, s.settle_count)))
            else:
                nw = list(s.w)
                if wi == "WAIT_ACQ":
                    nw[i] = "IDLE"  # busy -> retry later
                out.append((f"redis: exec acquire.lua(req{i}) -> BUSY", State(tuple(nw), tuple(na), s.rb_pending, s.st_pending, s.conc, s.done, s.settle_count)))

        # 4. Redis executes rollback settle.lua (limiter.rs:299-301, settle.lua:14,41-43,67)
        if s.rb_pending[i]:
            nr = list(s.rb_pending); nr[i] = False
            nw = list(s.w)
            if wi == "TIMED_OUT":
                nw[i] = "ROLLBACK_DONE"
            if (not mutate_drop_done_guard) and (i in s.done):
                out.append((f"redis: exec rollback settle.lua(req{i}) -> SKIPPED(done)", State(tuple(nw), s.acq_pending, tuple(nr), s.st_pending, s.conc, s.done, s.settle_count)))
            else:
                new_conc = s.conc - {i}
                new_done = s.done | {i}
                out.append((f"redis: exec rollback settle.lua(req{i}) -> ZREM+SET_DONE", State(tuple(nw), s.acq_pending, tuple(nr), s.st_pending, new_conc, new_done, s.settle_count)))

        # 5. Streaming finishes or client drops -> StreamGuard triggers settle once (proxy.rs:489-526)
        if wi == "STREAMING":
            nw = list(s.w); nw[i] = "DONE"
            ns = list(s.st_pending); ns[i] = True
            out.append((f"req{i}: StreamGuard trigger_settle", State(tuple(nw), s.acq_pending, s.rb_pending, tuple(ns), s.conc, s.done, s.settle_count)))
            if mutate_drop_done_guard and s.settle_count[i] < 2:
                # Mutated model: simulate a bug where StreamGuard fires settle twice
                out.append((f"req{i}: [MUTATED] duplicate settle", State(s.w, s.acq_pending, s.rb_pending, tuple(ns), s.conc, s.done, s.settle_count)))

        # 6. Redis executes normal stream settle.lua (settle.lua:14-67)
        if s.st_pending[i]:
            ns = list(s.st_pending); ns[i] = False
            if (not mutate_drop_done_guard) and (i in s.done):
                out.append((f"redis: exec stream settle.lua(req{i}) -> SKIPPED(done)", State(s.w, s.acq_pending, s.rb_pending, tuple(ns), s.conc, s.done, s.settle_count)))
            else:
                new_conc = s.conc - {i}
                new_done = s.done | {i}
                nsc = list(s.settle_count); nsc[i] += 1
                out.append((f"redis: exec stream settle.lua(req{i}) -> SETTLED", State(s.w, s.acq_pending, s.rb_pending, tuple(ns), new_conc, new_done, tuple(nsc))))

        # 7. Redis executes renew.lua (renew.lua checks ZSCORE first -> never re-adds removed member)
        if wi == "STREAMING":
            # renew.lua only updates score if member is already in conc; state unchanged
            pass

    return out


def check_bfs(*, mutate_drop_done_guard: bool = False) -> dict[str, list[str] | None]:
    init = State(
        w=("IDLE", "IDLE"),
        acq_pending=(False, False),
        rb_pending=(False, False),
        st_pending=(False, False),
        conc=frozenset(),
        done=frozenset(),
        settle_count=(0, 0),
    )
    q = deque([init])
    parent: dict[State, tuple[State | None, str | None]] = {init: (None, None)}
    violations: dict[str, list[str] | None] = {
        "Inv1_ConcurrencyBound": None,
        "Inv2_SettleOnce": None,
        "Inv3_NoLeakedHoldAfterRollback": None,
    }

    def trace(st: State) -> list[str]:
        steps = []
        cur: State | None = st
        while cur is not None:
            p, act = parent[cur]
            if act is not None:
                steps.append(act)
            cur = p
        steps.reverse()
        return steps

    while q:
        s = q.popleft()
        if violations["Inv1_ConcurrencyBound"] is None and len(s.conc) > 1:
            violations["Inv1_ConcurrencyBound"] = trace(s)
        if violations["Inv2_SettleOnce"] is None and any(c > 1 for c in s.settle_count):
            violations["Inv2_SettleOnce"] = trace(s)
        # Quiescent check for req i: rollback finished, no pending messages for i, yet i is still in conc!
        for i in (0, 1):
            if (
                violations["Inv3_NoLeakedHoldAfterRollback"] is None
                and s.w[i] == "ROLLBACK_DONE"
                and not s.acq_pending[i]
                and not s.rb_pending[i]
                and i in s.conc
            ):
                violations["Inv3_NoLeakedHoldAfterRollback"] = trace(s)

        for act, nxt in step_all(s, mutate_drop_done_guard=mutate_drop_done_guard):
            if nxt not in parent:
                parent[nxt] = (s, act)
                q.append(nxt)

    print(f"[BFS] Explored {len(parent)} reachable states (mutate={mutate_drop_done_guard})")
    for name, cex in violations.items():
        if cex is None:
            print(f"  PASS  {name}")
        else:
            print(f"  FAIL  {name} (shortest counterexample: {len(cex)} steps):")
            for idx, step in enumerate(cex, 1):
                print(f"        {idx}. {step}")
    return violations


# =============================================================================
# Part B: Z3 SMT Verification of Cost & Sliding-Window Quota Math
# =============================================================================


def check_z3(*, mutate_cost_clamp: bool = False) -> bool:
    ok = True

    # 1. cost_usd >= 0 for all valid non-negative prices and token counts (tracking.rs:36-47)
    s1 = z3.Solver()
    in_tok, out_tok, cached_tok = z3.Reals("in_tok out_tok cached_tok")
    p_in, p_out, p_cached = z3.Reals("p_in p_out p_cached")
    s1.add(in_tok >= 0, out_tok >= 0, cached_tok >= 0)
    s1.add(p_in >= 0, p_out >= 0, p_cached >= 0)
    if mutate_cost_clamp:
        # Mutated: forget `.min(usage.input_tokens)` clamp!
        eff_cached = cached_tok
    else:
        eff_cached = z3.If(cached_tok <= in_tok, cached_tok, in_tok)
    uncached = in_tok - eff_cached
    cost = (uncached * p_in + eff_cached * p_cached + out_tok * p_out) / 1_000_000
    s1.add(cost < 0)
    res1 = s1.check()
    if res1 == z3.unsat:
        print(f"[Z3]  PASS  cost_usd_non_negative (mutate={mutate_cost_clamp})")
    else:
        print(f"[Z3]  FAIL  cost_usd_non_negative (mutate={mutate_cost_clamp}): {s1.model()}")
        ok = False

    # 2. Sliding-window GCRA bound (limiter.rs:514-534, acquire.lua:23-26):
    # With factor = 0.5, capacity_eff = 0.5 * C * headroom.
    # Max units admitted in any rolling window of length W is:
    #   burst (W / per_unit) + refill over W (W / per_unit) = 2 * capacity_eff = C * headroom <= C.
    s2 = z3.Solver()
    C, headroom, W = z3.Reals("C headroom W")
    s2.add(C > 0, headroom > 0, headroom <= 1, W > 0)
    cap_eff = z3.RealVal("0.5") * C * headroom
    per_unit = W / cap_eff
    max_units_in_window = (W / per_unit) + (W / per_unit)
    s2.add(max_units_in_window > C)
    res2 = s2.check()
    if res2 == z3.unsat:
        print("[Z3]  PASS  sliding_window_never_exceeds_limit_C")
    else:
        print(f"[Z3]  FAIL  sliding_window_never_exceeds_limit_C: {s2.model()}")
        ok = False

    return ok


def main() -> int:
    mutate = "--mutate" in sys.argv
    v = check_bfs(mutate_drop_done_guard=mutate)
    z = check_z3(mutate_cost_clamp=mutate)
    any_fail = any(x is not None for x in v.values()) or (not z)
    return 1 if any_fail else 0


if __name__ == "__main__":
    raise SystemExit(main())
