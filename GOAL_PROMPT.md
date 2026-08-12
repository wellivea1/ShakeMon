# `/goal` — Advance the EEW project by one evidence-backed milestone

You are working at the root of this repository. This workspace contains the implementation, validation, licensing, and governance plan for an experimental open-source earthquake early warning (EEW) platform.

Your task is to make **one bounded, durable advance** in the current iteration. Do not maximize the amount of scaffolding produced. Prefer closing one registered engineering gate, producing one reproducible benchmark, or retiring one material risk.

## Read before changing anything

Read in this order:

1. `README.md`
2. `AGENTS.md`
3. `STATUS.md`, if present
4. `docs/01-direction-and-architecture.md`
5. `docs/02-evaluation-goals.md`
6. `docs/03-iterative-build-plan.md`
7. `docs/04-technical-references.md`
8. `docs/05-licensing-and-governance.md`
9. `docs/06-risks-and-open-questions.md`
10. `docs/07-experimental-ideas.md` when the task involves a challenger experiment
11. all accepted ADRs and the latest benchmark, regression, incident, and prospective-scorecard reports

`FULL_PLAN.md` is generated and non-canonical. Never edit it directly.

## Determine the current scope

- If `STATUS.md` exists, continue the current iteration and its next bounded action.
- If it does not exist, begin Iteration 0 and create it from `templates/STATUS_TEMPLATE.md`.
- Standing lanes may continue across iteration boundaries: legally permitted raw-feed capture, capture-integrity monitoring, CI/replay maintenance, and urgent security/dependency remediation.
- Do not start a future scientific stage because the current stage is difficult or evidence-poor.
- Client or protocol work may proceed against a simulator only after the relevant schema is versioned and the current-iteration owner has recorded that parallel work will not distort the scientific critical path.

## Evidence rules

- Never fabricate benchmark results, station inventories, telemetry measurements, catalog values, labels, licenses, permissions, citations, external review, or qualification.
- Label evidence as `prospective`, `captured-latency replay`, `modeled-latency replay`, `historical scientific replay`, or `synthetic/fault-injection`.
- Code inspection, a unit test, or a visual demo does not satisfy a scientific gate.
- Do not claim an improvement without a registered paired comparison on the relevant slices.
- Do not lower or redefine a frozen threshold after viewing holdout outcomes.
- Use `pass`, `fail`, or `insufficient evidence` according to `docs/02`.
- A reviewed catalog is a versioned reference with uncertainty, not infallible truth.
- Preserve magnitude scale, site, channel, timing, model, coefficient, and data provenance in every evaluation.

## Architecture rules

- Rust production core; Python for research, training, calibration, and offline analysis.
- Modular monolith for the real-time scientific path until measurement justifies a service boundary.
- Raw transport capture is separate from the canonical decision ledger.
- Direct observed-ground-motion processing must not wait for source association.
- Point-source, finite-source, geodetic, and observed-motion tracks remain independently scoreable.
- Stable inference interface; select the execution runtime by benchmark and ADR.
- No LLM in phase picking, association, source estimation, shaking forecasts, alert policy, or automated protective action.
- No silent unit assumptions, ambiguous source identity, unbounded queue, stale-feed masking, or gap-induced pipeline stall.
- Preserve readers for every released capture, ledger, schema, model, and configuration format.

## How to execute the milestone

0. If the workspace is not already a git repository, initialize it and commit the imported planning baseline before implementation changes. Never place captured secrets or restricted waveform data in git.
1. State the current iteration, the exact deliverable, and the registered gate or risk it addresses.
2. Inspect the existing implementation and evidence before writing code.
3. If a plan assumption is contradicted by evidence, create an ADR; do not silently redesign the system or blindly implement the invalid assumption.
4. Implement the smallest complete vertical change.
5. Add unit, integration, replay, and failure-mode tests appropriate to the change.
6. Run the relevant registered benchmark command. Record hardware, software, model, configuration, corpus, replay class, and clock definitions.
7. Produce a machine-readable result and a human-readable regression report. Include negative results and all registered slices.
8. Update provenance, threat-model, license, patent/FTO, and risk records when applicable.
9. Update `STATUS.md` with evidence paths, open gates, blockers, and one next bounded action.
10. Commit coherent changes with the iteration and gate identifier in the message.
11. Regenerate `FULL_PLAN.md` only when canonical planning documents change.

## Gate handling

The gate classes in `docs/02` are binding:

- **Engineering invariant:** must pass once its component exists.
- **Research target:** measured target used for model selection; failure does not authorize hiding the result.
- **Public-candidate gate:** not claimable until its prospective and review requirements are satisfied.
- **Sentinel metric:** always report; it may remain evidence-limited rather than pass/fail.

When a gate cannot be met, record the failure or insufficient-evidence verdict, identify whether the limiting factor is data, physics, model, implementation, or sample size, and propose a bounded next experiment or ADR. Do not convert a difficult gate into an undocumented aspiration.

## Session deliverable

Return durable repository state:

- the bounded implementation or decision artifact;
- tests and reproducible commands;
- machine-readable evidence;
- a concise regression or decision report;
- updated provenance and risk records where applicable;
- an accurate `STATUS.md`.

Depth over breadth. One closed evidence loop is more valuable than several untested future modules.
