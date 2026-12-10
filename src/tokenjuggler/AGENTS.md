# tokenjuggler package

The client routes model calls and tracks shared quota use.
Details: `README.agentk.md`. Shared rules: the root map.

## Map

| Path | What |
|---|---|
| `client.py` | Public client, task context, central reload and cleanup |
| `router.py` | Capability filtering, admission, failover and settlement |
| `settings.py` | Validated configuration models and YAML parsing |
| `registry.py` | Models, deployments and credential/endpoint resolution (`secrets.py` for env + optional `ssm://`) |
| `limiter/` | Quota accounting, Redis Lua and in-process backend |
| `adapters/` | Provider request conversion and error translation |
| `native/` | Native SDK clients and routing transports |
| `runtime.py` | Active calls and worker observations |
| `tracking.py` | Usage records and cost rollups |
| `cli.py` | Command-line operations |
| `templates/` | Starter YAML configurations |
| `ui/` | Optional admin server and static interface |
| `utils/` | Shared logging helper |
| `docs/` | Human-written guides; report drift without edits |

## Run

From the repository root:
```bash
uv run tokenjuggler --help
```

## Rules

- Keep task and job identities intact through unified and native calls.
- Central version changes must not erase usage debt or invalidate cleanup of existing holds.

## Further reading

- `README.agentk.md` — code flow, checks and failure boundaries.
- `docs/README.md` — guide selection for users and administrators.
