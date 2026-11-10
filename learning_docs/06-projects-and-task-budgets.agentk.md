---
title: "Share capacity between projects and tasks"
units: [src/tokenjuggler, tests, experiments, examples]
source_paths: ["src/tokenjuggler/client.py", "src/tokenjuggler/limiter/__init__.py", "src/tokenjuggler/router.py", "src/tokenjuggler/settings.py", "tests/test_project_quotas.py", "tests/test_tasks.py"]
source_commit: f614752425d9f096f848c3971f3f512c004b9cf7
---

# Share capacity between projects and tasks

## Simple summary

A project names the application using a shared account. A task names a workload within that project.
Project fractions divide individual deployment limits. Absolute project/task budgets limit use across routes and models.
A job ID labels one execution; it does not allocate separate capacity.

## A concrete example

This invented fragment adds a project to the complete chapter 01 configuration:

```yaml
projects:
  tutorial-app:
    cap: 0.8
    reserve: 0.3
    limits: {rpm: 100, tpm: 10000, max_concurrent: 10}
    tasks:
      interactive:
        limits: {rpm: 80, max_concurrent: 8}
        reserve: {rpm: 40, max_concurrent: 4}
        lend_idle: false
      batch:
        limits: {rpm: 20, max_concurrent: 3}
```

```python
await tj.generate("demo", "Name one planet.", task_id="interactive", job_id="run-123")
with tj.task("batch", job_id="import-123"):
    await tj.openai("demo").responses.create(model="demo", input="hi", max_output_tokens=32)
rows = await tj.usage(by_task=True)
```

The configuration fragment is validated as policy, but it does not raise a provider's real quota.

## The exact path

1. **Validate task allocations.** `ProjectConfig._check_task_reserves()` checks task IDs, reserve totals, and parent ceilings. Code: [src/tokenjuggler/settings.py:269](../src/tokenjuggler/settings.py#L269).
2. **Bind workload identity.** `task()` stores client-specific task/job values in coroutine-local context. Explicit call values override the context. Code: [src/tokenjuggler/client.py:188](../src/tokenjuggler/client.py#L188).
3. **Reject unknown or paused tasks.** `Limiter.task_policy()` checks that the task belongs to the current project and is enabled. Code: [src/tokenjuggler/limiter/__init__.py:143](../src/tokenjuggler/limiter/__init__.py#L143).
4. **Build absolute budgets.** `_task_plan()` adds project/task rate checks, concurrency ceilings, and reserve choices per resource kind. Code: [src/tokenjuggler/limiter/__init__.py:154](../src/tokenjuggler/limiter/__init__.py#L154).
5. **Select deployment fractions.** `_sources()` tries own deployment reserve, shared pool, then eligible lent reserves. Code: [src/tokenjuggler/limiter/__init__.py:230](../src/tokenjuggler/limiter/__init__.py#L230).
6. **Commit and later refund.** Admission must pass every scope. The hold keeps the actual selected rate and concurrency sources for settlement. Code: [src/tokenjuggler/limiter/__init__.py:263](../src/tokenjuggler/limiter/__init__.py#L263).

## Diagram

```mermaid
flowchart TD
    n0["Validate task allocations"]
    n1["Bind workload identity"]
    n0 --> n1
    n2["Reject unknown or paused tasks"]
    n1 --> n2
    n3["Build absolute budgets"]
    n2 --> n3
    n4["Select deployment fractions"]
    n3 --> n4
    n5["Commit and later refund"]
    n4 --> n5
    n0 -->|Invalid input or unavailable state| failure["Stop and inspect the failure cases"]
```

## How the parts work

### Caps, reserves, and lending

A cap is a ceiling. A reserve protects a share. Deployment reserves sum to at most 1.0; deployment caps may total more than 1.0.
An unlisted project can use unreserved shared capacity. If every slice is reserved and nothing is lent, it can have no route capacity.
`lend_idle` lets another caller consume a reserve while available. This is borrowing capacity, not preempting a running call.
Rate capacity refills over time. A reserve owner is not guaranteed instant repayment after others borrow it.

### Absolute budgets across all routes

`projects.<name>.limits` applies across models, deployments, and replicas sharing Redis and namespace.
Task ceilings apply in addition to that project limit and the provider/account/deployment checks.
An absolute task reserve needs a corresponding positive project limit. Enabled task reserves must fit within each parent resource limit.
Task sources are chosen independently per resource: one pool can fund requests while another funds token or concurrency needs.
All needed sources must fit before admission commits. Failing over does not bypass the task's attempt budget.

### Pause, identity, and concurrency

Task IDs use letters, digits, underscores, dots, and hyphens. Set `enabled: false` to pause.
Zero or unset ceilings mean unlimited for that kind; zero does not pause a task.
`job_id` labels observations and records. Giving every call a new job ID does not grant a new quota.
`ContextVar` keeps task context isolated between concurrent coroutines and between clients.
Project concurrency and task concurrency are separate ceilings. Requests also hold any applicable account/deployment concurrency leases.


## What comes out

A task-tagged attempt appears in project totals and task totals. Untagged attempts appear only in project totals.
The Runtime dashboard can show project, task, job, deployment, state, and loaded configuration version.

## Failure and edge cases

Unknown or paused task IDs raise `ValueError` before provider execution.
New task policy is enforced on admission after central refresh; running attempts finish with their original hold.
One user request may spend several RPM units if it fails over. A task limit is an attempt budget, not a count of successful user answers.

## Next

- [Call providers through adapters or native SDKs](07-provider-adapters-and-native-streams.agentk.md)
- [Reading index](00-start-here.agentk.md)
- [Interactive reading index](interactive_l_docs/index.html)

## Quiz

1. **Easy.** What does a task identify?
2. **Easy.** What does job_id do?
3. **Medium.** How do a task ceiling and project ceiling interact?
4. **Medium.** How do you pause a task?
5. **Hard.** Why does failover still consume task request capacity?
6. **Hard.** Why can lending delay the reserve owner?

<details>
<summary>Check your answers</summary>

1. **Easy.** A configured workload within one project. Task policy sits under project configuration. [src/tokenjuggler/settings.py:246](../src/tokenjuggler/settings.py#L246)

2. **Easy.** Labels one execution for records and observations. job_id travels with the request; the task plan allocates by task, not job. [src/tokenjuggler/limiter/__init__.py:154](../src/tokenjuggler/limiter/__init__.py#L154)

3. **Medium.** Both must permit the same provider attempt. Required project and task buckets are included together. [src/tokenjuggler/limiter/__init__.py:154](../src/tokenjuggler/limiter/__init__.py#L154)

4. **Medium.** Set enabled to false and publish the configuration. Zero means unlimited; task_policy explicitly checks enabled. [src/tokenjuggler/limiter/__init__.py:143](../src/tokenjuggler/limiter/__init__.py#L143)

5. **Hard.** Every admitted provider attempt checks the shared task budget. The same task_id enters each admission, across route changes. [src/tokenjuggler/router.py:94](../src/tokenjuggler/router.py#L94)

6. **Hard.** Borrowed rate capacity must refill before it becomes available. Sources are capacity buckets, not an immediate reclaim mechanism. [src/tokenjuggler/limiter/__init__.py:230](../src/tokenjuggler/limiter/__init__.py#L230)

</details>
