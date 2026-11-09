# Experiment ledger

One row per experiment folder beside this file, updated by the `lineage`
skill when a run finishes. Every row has an outcome; one not run yet says
`pending: not run yet`. "Decision" is an id in `DECISIONS.agentk.md`.

| Folder | Question | Scale | Outcome | Report | Decision |
|---|---|---|---|---|---|
| `results/` | exp1_gemini38_primary | Saved historical run | 8/14 calls succeeded | `results/exp1_gemini38_primary_20260925_235847.json` | none |
| `results/` | exp2_gpt56terra_primary | Saved historical run | 8/12 calls succeeded | `results/exp2_gpt56terra_primary_20260925_235908.json` | none |
| `results/` | exp3_latency_20260926_004213 | Saved historical run | Recorded latency measurements; see report | `results/exp3_latency_20260926_004213.json` | none |

Other live smoke and model-validation reports are stored in `results/`. No new provider calls ran during setup.
