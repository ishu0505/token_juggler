---
name: tokenjuggler-setup
description: Configure, validate, and wire TokenJuggler (local YAML, central Redis config, env vars, AWS SSM references, Admin UI, or Rust HTTP gateway) in any project. Works in Claude Code, Codex, and Antigravity.
---

# TokenJuggler Setup Skill

Use this skill when the user wants to configure `tokenjuggler`, map LLM provider
accounts (env vars or AWS SSM Parameter Store), validate routes, push central
config to Redis, or wire a service to `TokenJuggler` or `tokenjuggler-gateway`.

## 1. Check the environment

Run from the target project root:
```bash
tokenjuggler --help
```
If `tokenjuggler` is not installed yet, install only the extras the project needs:
- Python library: `uv add tokenjuggler` (plus extras `[openai]`, `[gemini]`, `[anthropic]`, `[ui]`)
- Optional AWS SSM `ssm://` runtime resolution in Python: install `boto3`

## 2. Create or inspect `tokenjuggler.yaml`

- Starter file:
  ```bash
  tokenjuggler init -t minimal   # or: full | central
  ```
- Account credentials & endpoints:
  - **Env vars (default, cloud-agnostic):** set `api_key_env`, `token_env`, `host_env`, `base_url_env` (never hardcode secret values in YAML).
  - **AWS SSM Parameter Store (optional):** any `*_env` field (including `base_url_env`) accepts `ssm:///path/to/param` or `ssm://<region>/path/to/param`.
    - Python resolves `ssm://` via `boto3` while building each registry. After updating a parameter, use `tokenjuggler config push tokenjuggler.yaml --force` to make centrally connected Python clients rebuild their registries and pick up the new value without restarting.
    - Rust `tokenjuggler-gateway` reads env vars injected by ECS/EKS or a preloaded `TOKENJUGGLER_SSM_MAP_JSON` mapping `ssm://...` to values. Restart the gateway after updating its injected environment.
  - Never set both `base_url` and `base_url_env` on the same account.

## 3. Validate with machine-readable JSON

Always verify before wiring application code:
```bash
tokenjuggler check --json
tokenjuggler projects --json
```
- Exit code `0` means at least one deployment is routable; inspect `unavailable` for any missing env vars or SSM paths.
- Never print raw secret values when debugging.

## 4. Central Redis config & Admin UI (optional)

- Push validated YAML to Redis:
  ```bash
  tokenjuggler config push tokenjuggler.yaml
  ```
- Launch the local browser editor (`127.0.0.1:8765`):
  ```bash
  tokenjuggler ui            # local YAML
  tokenjuggler --central ui  # central Redis config
  ```

## 5. Wire the application

- **Python unified API:**
  ```python
  tj = TokenJuggler.from_config("tokenjuggler.yaml", project="my-app")
  # or central: tj = await TokenJuggler.connect(os.environ["REDIS_URL"], project="my-app")
  ```
- **Python native SDKs (zero prompt rewrite):** `tj.openai()`, `tj.anthropic()`, `tj.genai()`.
- **Rust HTTP gateway (`tokenjuggler-gateway`):** point the caller SDK's `base_url` at the gateway URL and send the caller key in `Authorization: Bearer <key>` (mapped server-side in `TOKENJUGGLER_GATEWAY_KEYS_JSON` to a caller identity).

## Installing this skill in an agent

Copy this folder (`skills/tokenjuggler-setup/`) into:
- **Claude Code:** `.claude/skills/tokenjuggler-setup/` (or `~/.claude/skills/tokenjuggler-setup/`)
- **Codex:** `.agents/skills/tokenjuggler-setup/` (or `~/.agents/skills/tokenjuggler-setup/`)
- **Antigravity:** `~/.gemini/config/skills/tokenjuggler-setup/`
