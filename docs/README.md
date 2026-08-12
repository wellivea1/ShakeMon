# Open-Source Earthquake Early Warning Program

This repository is a **planning, implementation, and validation workspace**, not an implemented or qualified warning system. It defines how to build and evaluate an experimental open-source earthquake early warning (EEW) platform without treating a convincing demo as evidence of scientific or operational performance.

The archived GlobalQuake 0.11.0 codebase is used as a behavioral baseline, product-feature checklist, and source of historical implementation lessons. The plan recommends a clean-room greenfield implementation rather than a gradual rewrite.

## Recommended direction

- **Production scientific core:** Rust.
- **Initial deployment:** modular monolith with bounded in-process queues; split services only when measured scaling, trust, hardware, licensing, or fault-containment needs justify it.
- **Research, training, and offline evaluation:** Python.
- **Production ML inference:** versioned runtime abstraction selected by benchmark and ADR; ONNX Runtime is the initial candidate.
- **Desktop application:** independent Rust background alert service plus a lightweight Tauri 2 interface, provisionally TypeScript/Svelte.
- **Evidence:** append-only raw transport capture plus a canonical replayable decision ledger referencing raw segments.
- **Scientific products:** independently scoreable point-source, direct observed-motion, finite-source, and geodetic tracks.
- **First region:** selected by a measured public-data/provider/licensing audit, not assumed in advance.
- **Global operation:** explicitly lower confidence until each region has its own latency, velocity, station, magnitude, ground-motion, site, noise, and policy package.

## Canonical documents

The split documents are canonical. [`FULL_PLAN.md`](FULL_PLAN.md) is generated for convenient reading and must not be edited directly.

- [`AGENTS.md`](AGENTS.md) — standing instructions and evidence rules for coding agents
- [`GOAL_PROMPT.md`](GOAL_PROMPT.md) — repository-level prompt for beginning or resuming a bounded milestone
- [`docs/01-direction-and-architecture.md`](docs/01-direction-and-architecture.md) — direction, GlobalQuake findings, dataflow, deployment shape, and product contracts
- [`docs/02-evaluation-goals.md`](docs/02-evaluation-goals.md) — gate classes, latency clocks, scientific metrics, corpus, reference policy, and statistics
- [`docs/03-iterative-build-plan.md`](docs/03-iterative-build-plan.md) — iteration sequence, exit gates, vertical slices, and agent-ready goal prompts
- [`docs/04-technical-references.md`](docs/04-technical-references.md) — standards, operational evidence, repositories, papers, and cautions
- [`docs/05-licensing-and-governance.md`](docs/05-licensing-and-governance.md) — licensing strategies, provenance, release stages, privacy, security, and claim control
- [`docs/06-risks-and-open-questions.md`](docs/06-risks-and-open-questions.md) — risk register and decisions requiring measurements or ADRs
- [`docs/07-experimental-ideas.md`](docs/07-experimental-ideas.md) — bounded challenger experiments with promote/continue/kill rules
- [`REVIEW_NOTES.md`](REVIEW_NOTES.md) — findings and changes from the latest technical review

## Current project state and working records

- [`STATUS.md`](STATUS.md) — current iteration, gate evidence, blockers, and next bounded action
- [`adrs/`](adrs/README.md) — architecture decision records
- [`experiments/`](experiments/README.md) — preregistered challenger experiments
- [`reports/`](reports/README.md) — benchmark, prospective, regression, and incident reports

## Agent continuity templates

- [`templates/STATUS_TEMPLATE.md`](templates/STATUS_TEMPLATE.md)
- [`templates/ADR_TEMPLATE.md`](templates/ADR_TEMPLATE.md)
- [`templates/EXPERIMENT_RECORD_TEMPLATE.md`](templates/EXPERIMENT_RECORD_TEMPLATE.md)
- [`templates/BENCHMARK_REPORT_TEMPLATE.md`](templates/BENCHMARK_REPORT_TEMPLATE.md)
- [`templates/INCIDENT_REPORT_TEMPLATE.md`](templates/INCIDENT_REPORT_TEMPLATE.md)

## Documentation tools

- `python tools/build_full_plan.py` — regenerate `FULL_PLAN.md`
- `python tools/check_docs.py` — validate internal Markdown links and generated-plan freshness

## Central principle

The project should not be framed as “GlobalQuake, but faster.” It should be:

> A reproducible, multi-algorithm, uncertainty-calibrated EEW research and delivery platform with deterministic replay, explicit evidence provenance, and staged progression toward prospective validation.

The implementation order is:

1. define the metric, evidence, legal, and claim contracts;
2. audit real-time data and start permitted capture early;
3. build deterministic replay and executable gates;
4. establish simple causal baselines before learned challengers;
5. assemble continuous negative exposure and fault-injection evidence;
6. replace one scientific stage at a time;
7. complete end-to-end vertical slices before optional complexity;
8. validate frozen candidate lineages prospectively;
9. require independent review before public-candidate claims.

A visually impressive application without this structure is not evidence of earlier detection, better source estimation, more accurate shaking forecasts, or safer alerts.

## Current status

No implementation performance is asserted by these documents. The first coding milestone is Iteration 0 in [`docs/03-iterative-build-plan.md`](docs/03-iterative-build-plan.md): charter, rights/provenance strategy, threat/privacy model, measured regional data audit, and architecture decisions.
