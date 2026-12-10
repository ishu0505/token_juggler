# Todo

Next ID: 12

<!-- Ideas and follow-ups for a later session, one block per item. The todo
skill writes this file with sh .agents/kit/todo.sh (add, list, show, set,
done). Category is one of TODO_CATEGORIES in .agents/agent-kit.conf; Status
is open or doing. Refs are context for the work, not its limits. A done item
is deleted; git history keeps it. -->

## T-001: Enforce inference profiles by project and environment

Category: task
Status: open
Added: 2026-11-28
From: user idea
Refs: `src/tokenjuggler/settings.py`, `src/tokenjuggler/router.py`, `src/tokenjuggler/native/transport.py`

Bind deployment allowlists to projects and environments. Let a worker setting narrow the approved profile. Apply the policy to retries, fallbacks and native SDK calls, and reject requests when no approved route remains.

## T-002: Allocate shared provider capacity by environment

Category: task
Status: open
Added: 2026-11-28
From: user idea
Refs: `src/tokenjuggler/settings.py`, `src/tokenjuggler/limiter/`

Support exclusive account or deployment access and environment-level caps, reserves and idle lending across projects. Keep one accounting authority per upstream quota pool, including when callers run in multiple AWS accounts.

## T-004: Package the AWS gateway as a Terraform module

Category: task
Status: open
Added: 2026-11-28
From: user idea
Refs: `docker-compose.yml`, `src/tokenjuggler/docs/management-and-deployment.md`, `docs/decisions/D-002-rust-gateway-python-library.agentk.md`

Provide a versioned AWS module and an example caller deploying the Rust gateway image (`D-002`). Integrate with existing network, Redis, secrets and Terraform ownership. Keep existing Databricks endpoints in their current stack and publish routing policy separately.

## T-005: Define the gateway deployment contract for Azure and GCP

Category: task
Status: open
Added: 2026-11-28
From: user idea
Refs: `docker-compose.yml`, `src/tokenjuggler/docs/management-and-deployment.md`, `docs/decisions/D-002-rust-gateway-python-library.agentk.md`

Keep the Rust gateway image (`D-002`) and runtime configuration portable. Identify the ingress, identity, secrets and Redis interfaces Azure and GCP modules would supply. Add cloud-specific modules when a deployment needs them.
