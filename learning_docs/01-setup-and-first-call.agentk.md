---
title: "Install, configure, and make your first call"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["pyproject.toml", "src/tokenjuggler/cli.py", "src/tokenjuggler/client.py", "src/tokenjuggler/registry.py", "src/tokenjuggler/templates/__init__.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Install, configure, and make your first call

## Simple summary

Tokenjuggler runs inside your Python application. It needs a configuration and the SDK for each provider you use.
Start with one process and a local file. Add shared Redis before several processes use the same real provider quota.
The examples below use an invented logical model named `demo`. You must supply a real model ID and credentials to make a live call.

## A concrete example

Use Python 3.12 or later. From this repository, install its locked development environment:

```sh
uv sync --locked
uv run tokenjuggler --help
```

For another application with a local checkout, install only its needed extras:

```sh
uv add "tokenjuggler[openai] @ ../token_juggler"
# Optional browser editor:
uv add "tokenjuggler[ui] @ ../token_juggler"
```

Replace the checkout path for your machine. This local-source route does not depend on whether a package release exists.
Obtain a credential through your provider and export `OPENAI_API_KEY` in your shell. Do not put its value in YAML.
Save this complete configuration as `demo.yaml`. The provider model ID below is deliberately invented; replace it with one your account can use.

```yaml
namespace: tutorial
redis: {url_env: null}
defaults:
  limits: {rpm: 30, input_tpm: 30000, output_tpm: 10000}
  max_output_tokens: 64
accounts:
  primary: {provider: openai, api_key_env: OPENAI_API_KEY}
models:
  demo:
    family: gpt
    deployments:
      - {account: primary, model_id: replace-with-accessible-model-id}
```

```sh
uv run tokenjuggler --config demo.yaml check
# Optional live check; this sends a billed provider request:
uv run tokenjuggler --config demo.yaml verify --model demo
```

Save this as `first_call.py`, then run `uv run python first_call.py` after replacing the model ID:

```python
import asyncio
from tokenjuggler import TokenJuggler

async def main():
    async with TokenJuggler.from_config("demo.yaml", project="tutorial-app") as tj:
        result = await tj.generate("demo", "Name one planet.", max_output_tokens=32)
        print(result.text, result.deployment, result.usage)

if __name__ == "__main__":
    asyncio.run(main())
```

`redis.url_env: null` makes this first example explicitly local. Remove that setting and set `REDIS_URL` when using shared Redis.

## The exact path

1. **Install the required SDK.** The core package keeps provider libraries optional. A missing SDK makes its routes unavailable. Code: [pyproject.toml:1](../pyproject.toml#L1).
2. **Validate the configuration.** `cmd_check()` loads the file, resolves routes, and prints unavailable reasons. It does not call a model. Code: [src/tokenjuggler/cli.py:70](../src/tokenjuggler/cli.py#L70).
3. **Create the client.** `from_config()` parses the file. The constructor chooses Redis when configured, otherwise a new local backend. Code: [src/tokenjuggler/client.py:105](../src/tokenjuggler/client.py#L105).
4. **Send one logical request.** `generate()` converts text into parts, validates task identity, and enters routing. Code: [src/tokenjuggler/client.py:203](../src/tokenjuggler/client.py#L203).
5. **Close owned resources.** The async context manager calls `aclose()` to stop background work and close clients and streams. Code: [src/tokenjuggler/client.py:298](../src/tokenjuggler/client.py#L298).

## Diagram

```mermaid
flowchart TD
    n0["Install the required SDK"]
    n1["Validate the configuration"]
    n0 --> n1
    n2["Create the client"]
    n1 --> n2
    n3["Send one logical request"]
    n2 --> n3
    n4["Close owned resources"]
    n3 --> n4
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Local setup and shared setup

A backend is the object that stores quota state. Each default local client gets its own backend; two independently created clients do not share counters automatically.
Use one client per process. Use one Redis endpoint and namespace across processes that share provider accounts.
A development Redis can run with `docker run --rm --name tutorial-redis -p 127.0.0.1:6379:6379 redis:7-alpine`.
Then set `REDIS_URL=redis://localhost:6379/0` and let `redis.url_env` use its default `REDIS_URL`.
Central setup adds a published configuration in Redis; follow chapter 05 for the publish/connect sequence.

### Environment and command order

The CLI loads `.env` from its working directory. Existing environment variables win.
Library applications do not load `.env` themselves; export the variables or call `dotenv.load_dotenv()` before creating the client.
Global CLI options such as `--config`, `--central`, `--redis`, `--namespace`, and `--project` go before the subcommand.
`tokenjuggler init -t minimal -o demo.yaml` creates a starter instead of hand-writing a file. Edit its provider IDs and limits for your account.
Installing the UI extra is separate from starting `tokenjuggler ui`.

### Where to check defaults

The package requires Python 3.12+. Default output is 4096 tokens, wait is 60 seconds, and provider timeout is 180 seconds.
The tutorial lowers the output cap to reduce reservations. It supplies example limits rather than claiming they match your provider.


## What comes out

The call returns a `Response`. Read `text`, `deployment`, `usage`, `cost_usd`, and `attempts`.
`check` confirms local readiness, not account access. Only a live provider response proves the selected endpoint accepts that model.

## Failure and edge cases

A missing YAML file raises `ConfigError`. A missing credential or SDK removes that route from the registry.
If no route remains, `check` exits with status 1. If a provider rejects a credential, fix that account configuration.
Do not run the live examples as part of an offline installation check. Real provider calls can incur charges.

## Next

- [Turn configuration into usable routes](02-configuration-and-registry.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** Where does tokenjuggler execute?
2. **Easy.** What does the check command prove?
3. **Medium.** Why export credentials before client creation?
4. **Medium.** What changes when a second process shares an account?
5. **Hard.** Why close the client during application shutdown?
6. **Hard.** Why can check succeed while the first live call fails?

<details>
<summary>Check your answers</summary>

1. **Easy.** Inside the application process. The client constructs local routing objects; there is no required gateway. [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48)

2. **Easy.** Local configuration and route readiness. It inspects the registry without invoking an adapter. A live response needs verify or generate. [src/tokenjuggler/cli.py:70](../src/tokenjuggler/cli.py#L70)

3. **Medium.** The registry resolves the named environment variables. Routes with missing named variables become unavailable. [src/tokenjuggler/registry.py:232](../src/tokenjuggler/registry.py#L232)

4. **Medium.** Both processes need the same shared quota backend. Separate local backends count independently and can overspend together. [src/tokenjuggler/client.py:48](../src/tokenjuggler/client.py#L48)

5. **Hard.** It owns pools, background work, and open streams. Closing releases owned resources; it does not reset shared quota. [src/tokenjuggler/client.py:298](../src/tokenjuggler/client.py#L298)

6. **Hard.** Readiness checks cannot prove remote permissions. Registry checks run locally. Provider access is tested only by a real request. [src/tokenjuggler/cli.py:110](../src/tokenjuggler/cli.py#L110)

</details>
