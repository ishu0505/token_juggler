# Tests

Offline tests for routing, quota accounting, configuration and the optional UI.
Details: `README.agentk.md`. Shared rules: the root map.

## Map

| Path | What |
|---|---|
| `conftest.py` | Shared configuration and backend fixtures |
| `test_limiter.py` | Limiter behavior |
| `test_project_quotas.py` | Shared project budgets |
| `test_tasks.py` | Task budgets and central updates |
| `test_stream_lifecycle.py` | Stream settlement and cancellation |
| `test_native.py` | Native SDK routing |
| `test_ui.py` | Admin server routes and validation |

## Run

From the repository root:
```sh
uv run pytest -q
```

## Rules

- Use fake providers and fakeredis for offline tests.
- Reuse the backend fixture when behavior must match both backends.
- Keep tests independent of real credentials.

## Further reading

- `README.agentk.md` — test organization and commands.
