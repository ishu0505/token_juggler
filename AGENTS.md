# tokenjuggler

A Python library for shared model quotas, routing, failover and cost tracking.
Priorities: **quota correctness**, **compatibility**, then **speed**.

## Where things are

| Path | What | Read first |
|---|---|---|
| `src/tokenjuggler/` | Public client, routing, limiter, providers and admin UI | `src/tokenjuggler/AGENTS.md` |
| `gateway/` | Standalone Rust HTTP inference gateway (`D-002`) | `gateway/AGENTS.md` |
| `tests/` | Pytest tests with fake providers and Redis | `tests/AGENTS.md` |
| `experiments/` | Live routing and latency experiments; saved results | `experiments/EXPERIMENTS.agentk.md` |
| `examples/` | Runnable examples and the Docu Nom Nom Anthropic and embeddings gateway configs | |
| `pyproject.toml` | Dependencies, extras, packaging and test settings | |
| `.github/workflows/` | Tests, package checks, releases and kit checks | |
| `DECISIONS.agentk.md` | Decisions, reasons and evidence | |
| `KIT.agentk.md` | How to use the agent kit here | |

Before working in a folder, read the maps on the path to it.
Read further files when the task needs them.

Start every reply with one line naming the agent-kit version, repo, level and
maps read. End every reply with one line naming the maps, skills and tools
used. When a kit hook gives you these lines, use its words.

## Code style

- Follow `.agents/kit/coding-standard.agentk.md`; these repo rules win on conflict.
- Match the existing Python types, async interfaces and Pydantic configuration models.
- Use Ruff as configured in `pyproject.toml`; avoid unrelated formatting changes.
- Run POSIX shell helpers with sh. Keep credentials in environment variables.
- When the user types /graphify, read the installed graphify skill first.

## Invariants

- Reserve quota before provider calls; keep route choice and Redis admission atomic.
- Keep Redis and in-process limiter behavior consistent; test both backends.
- Keep provider SDKs and the admin UI optional package dependencies.
- Keep concurrency holds until native streams close or finish; settle each hold once.

## Tasks

- Open a task file with the kit task helper when work spans sessions or units, needs plan approval, or preserves an investigation.
- Update Found, Decisions, Done and Next after each step. Continue from the task file.
- Put later ideas in the todo list through the todo skill.

## Check

```bash
uv run ruff check src tests
uv run pytest -q
sh .agents/kit/check.sh
```

## Docs

- Keep maps short. Put detail in the kit detail pages.
- Write only maps, pointer files, and Markdown ending in .agentk.md.
- Read other Markdown and report drift; do not edit it.
- Run wrap-up at the end of each task and before a pull request.
- Skills live in `.agents/skills/`. Run interactive-docs and arch-emulator only when requested.
