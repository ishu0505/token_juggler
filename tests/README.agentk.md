# Test guide

The shared backend fixture in `conftest.py` runs tests against an in-process backend and a Redis backend using fakeredis.
Fakeredis executes the real Lua scripts without a separate Redis server.

From the repository root, run `uv run pytest -q` for the full suite.
Run `uv run ruff check src tests` for the same lint scope as CI.
The task and stream lifecycle tests cover central policy changes and resource cleanup.
The native and adapter tests use controlled provider responses.
Live provider measurements belong in `experiments/`, outside this offline test command.
