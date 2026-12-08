# Using the agent kit in this repo

This repo uses [agent_dev_kit](https://github.com/ishu0505/agent_dev_kit). It gives coding agents short
maps (`AGENTS.md`), keeps the reason behind each choice
(`DECISIONS.agentk.md`), and checks that the docs stay true.

Every Markdown file the kit writes ends in `.agentk.md`, except `AGENTS.md`,
`CLAUDE.md` and `GEMINI.md`, which agents need by those exact names. The kit
never edits your other Markdown files, such as `README.md`: it reads them,
and tells you when one no longer matches the code.

| Situation | Do this |
|---|---|
| Fresh clone, once | `git config core.hooksPath .githooks` |
| Quick check (seconds, no AI) | `sh .agents/kit/check.sh` |
| End of a task, or before a PR | ask the agent: `wrap-up` |
| You wrote code by hand | `catch-up`: the agent explains it, proposes docs and docstrings, you approve |
| Explain a branch or PR, with a quiz | `explain-diff` (`explain-diff --post` adds it to the PR) |
| The same in plain words, quiz from easy to hard | `explain-d-ez` (`--post` adds it to the PR) |
| The same as an interactive page | `explain-d-in` |
| Check the docs after a pull of other people's work | `docs-sync` with scope `pulled` |
| Are code and docs in sync? | `docs-sync check` |
| Make the docs match the code | `docs-sync fix` |
| Learn the system | `learning-docs` (writes `learning_docs/`; pushed only in share mode `all` or `learning`) |
| Learn the system by clicking | `interactive-docs` (pages in `learning_docs/interactive_l_docs/`); `interactive-docs sync` updates them; `wrap-up` and `docs-sync` ask when they are stale |
| How does the system scale? | `arch-emulator`: a read-only review with gaps and fixes, in `learning_docs/architecture/` |
| Tidy agent and doc files | `agent-kit cleanup` |
| Record a decision or result | `lineage` |
| Which docs may be stale? | `sh .agents/kit/stale.sh` (read only) |
| A commit that needs no docs | put `[no-docs]` in its message |
| Add a service, package or experiment | `scaffold` |
| A long task (more than one session, more than one part, or a plan to approve) | the agent opens a task file: `sh .agents/kit/task.sh new <name>`; it lives in `.agents/work/` and is never committed |
| See open tasks | `sh .agents/kit/task.sh list` (the session start also names them) |
| Save an idea or follow-up for later | say "add to todo: ..."; the `todo` skill writes it to `TODO.agentk.md` with a category (task, bug, chore, experiment) and refs to files or folders |
| What is in the todo list? | say "what's in todo", or `sh .agents/kit/todo.sh list [category\|open\|doing]` (the session start counts them) |
| Work on a todo, or finish one | say "start T-007" (the agent reads its refs as context) or "T-007 is done" (the item is deleted) |
| Find folders agents should skip, or old copies that look like live code | `sh .agents/kit/candidates.sh [folder]` (read only); confirmed rows go in a map's "Do not read unless asked" and "Lookalikes" sections |
| How should agents write code here? | `.agents/kit/coding-standard.agentk.md`: loaded at every Claude, Codex and Antigravity session start; your map's `## Code style` wins on conflict. Turn it off with `CODING_STANDARD="off"` in `.agents/agent-kit.conf` |
| Edited a skill (copy mode) | `sh .agents/kit/sync-skills.sh` |
| Newer kit version | in the kit folder `git pull`, then ask the agent: `agent-kit upgrade` |

Two tasks that change the same code: give each its own branch, in its own
git worktree (`git worktree add ../<repo>-<task> -b <branch>`), so their
changes and task files do not mix.

On Windows, run the shell commands in Git Bash. How to call a skill: Claude Code and agy `/docs-sync check`; Codex `$docs-sync check`. Cursor,
Antigravity and other agents that load `.agents/skills`: name the skill.
Any agent: "Read `.agents/skills/docs-sync/SKILL.md` and run it in check
mode."

## Setup decisions

### D-001: Share the kit and learning docs

- **Date:** 2026-11-10
- **Status:** accepted
- **Supersedes:** none
- **Source:** [Agent kit settings](.agents/agent-kit.conf)
- **Decision:** Install agent-kit 0.13.1 with owned maps and share mode all in this personal repository.
- **Why:** The user said, "personal repo so we commit everyting ok" and approved the fresh setup.
- **Rejected:** Local-only sharing was offered. A separate reason for rejecting it was not recorded.
- **Evidence:** The user approved the proposed maps, hooks, CI check, decision index, experiment ledger and learning overview.
- **Cleanup:** Keep all human-written Markdown. No agent files or existing skills needed replacement. Remove nothing.
- **Commit scope:** Include existing project changes. Exclude all .DS_Store changes, as the user requested.
- **Reverse if:** Not recorded; ask before changing the sharing mode.
- **Open:** Historical architecture decisions and their original reasons are not recorded.
