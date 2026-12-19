# Decisions

The index of every decision: what was decided, why, and on what evidence.
Each decision is one file in `docs/decisions/`, named
`D-NNN-<short-name>.agentk.md` (`DECISIONS_DIR` in
`.agents/agent-kit.conf`), written with the `lineage` skill. A file is never
rewritten; a changed mind is a new decision, and the old one's status
becomes `superseded by D-NNN`. `check.sh` keeps this table and the files in
step.

| ID | Decision | Status | Date |
|---|---|---|---|
| [D-001](docs/decisions/D-001-share-agent-kit.agentk.md) | Share the kit and learning docs in this personal repo | moved to kit setup | 2026-11-10 |
| [D-002](docs/decisions/D-002-rust-gateway-python-library.agentk.md) | Build standalone HTTP gateway in Rust; keep in-process library in pure Python | accepted | 2026-11-30 |
| [D-003](docs/decisions/D-003-gateway-embeddings-and-retry-parity.agentk.md) | Serve OpenAI-compatible embeddings in the Rust gateway only; honor the retry policy there | accepted | 2026-12-18 |
