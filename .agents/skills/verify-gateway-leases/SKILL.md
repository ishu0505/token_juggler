---
name: verify-gateway-leases
description: Formally verify tokenjuggler-gateway concurrency lease protocol (BFS state-space check) and quota/cost arithmetic invariants (Z3 SMT).
sync_commit: e4f047f
covered_paths:
  - gateway/src/limiter.rs
  - gateway/src/proxy.rs
  - gateway/src/tracking.rs
  - src/tokenjuggler/limiter/lua/acquire.lua
  - src/tokenjuggler/limiter/lua/settle.lua
  - src/tokenjuggler/limiter/lua/renew.lua
---

# Verify: `tokenjuggler-gateway` Concurrency Leases & Quota Math

## What is verified

1. **Part A — Exhaustive BFS state-space check** (`N = 2` concurrent requests, `max_concurrent = 1`, exact atomic Redis Lua steps for `acquire.lua`, `settle.lua`, `renew.lua` + client timeout rollback + `StreamGuard`):
   - `Inv1_ConcurrencyBound`: Redis `{ns}:conc:*` cardinality never exceeds `max_concurrent`.
   - `Inv2_SettleOnce`: Each `request_id` settles usage at most once (`StreamGuard.settled` + `{ns}:done:<req_id>`).
   - `Inv3_NoLeakedHoldAfterRollback`: After a client acquire timeout and completed rollback `settle.lua`, `request_id` must not remain stuck in `{ns}:conc:*`.
2. **Part B — Z3 SMT proof (`z3-solver 5.5.0`):**
   - `cost_usd_non_negative`: `tracking::cost_usd` is always `>= 0` for all non-negative prices and token counts.
   - `sliding_window_never_exceeds_limit_C`: `Window::Sliding` (`factor = 0.5`) never admits more than `C` units in any rolling window `W`.

## Reproducible command

```bash
cd /Users/ishu/Projects/pers_random/token_juggler
uv run --with z3-solver python .agents/skills/verify-gateway-leases/verify_leases.py
# Mutation check (must fail):
uv run --with z3-solver python .agents/skills/verify-gateway-leases/verify_leases.py --mutate
```

## Bounds & assumptions

- BFS explores all interleavings for `N = 2` requests and `max_concurrent = 1` without modeling Redis `PEXPIRE` lease expiry (since holds must be released explicitly, not left hanging for 180s).
- Z3 models real arithmetic (`Reals`) rather than IEEE-754 `f64` rounding.
