# Consolidated EEW Project Plan

> **Generated file. Do not edit directly.**
> Regenerate with `python tools/build_full_plan.py` after changing canonical documents.

## Included files

- `README.md`
- `AGENTS.md`
- `GOAL_PROMPT.md`
- `docs/01-direction-and-architecture.md`
- `docs/02-evaluation-goals.md`
- `docs/03-iterative-build-plan.md`
- `docs/04-technical-references.md`
- `docs/05-licensing-and-governance.md`
- `docs/06-risks-and-open-questions.md`
- `docs/07-experimental-ideas.md`
- `REVIEW_NOTES.md`
- `templates/STATUS_TEMPLATE.md`
- `templates/ADR_TEMPLATE.md`
- `templates/EXPERIMENT_RECORD_TEMPLATE.md`
- `templates/BENCHMARK_REPORT_TEMPLATE.md`
- `templates/INCIDENT_REPORT_TEMPLATE.md`

---

<!-- BEGIN README.md -->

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

The split documents are canonical. [`FULL_PLAN.md`](../FULL_PLAN.md) is generated for convenient reading and must not be edited directly.

- [`AGENTS.md`](../AGENTS.md) — standing instructions and evidence rules for coding agents
- [`GOAL_PROMPT.md`](../GOAL_PROMPT.md) — repository-level prompt for beginning or resuming a bounded milestone
- [`docs/01-direction-and-architecture.md`](01-direction-and-architecture.md) — direction, GlobalQuake findings, dataflow, deployment shape, and product contracts
- [`docs/02-evaluation-goals.md`](02-evaluation-goals.md) — gate classes, latency clocks, scientific metrics, corpus, reference policy, and statistics
- [`docs/03-iterative-build-plan.md`](03-iterative-build-plan.md) — iteration sequence, exit gates, vertical slices, and agent-ready goal prompts
- [`docs/04-technical-references.md`](04-technical-references.md) — standards, operational evidence, repositories, papers, and cautions
- [`docs/05-licensing-and-governance.md`](05-licensing-and-governance.md) — licensing strategies, provenance, release stages, privacy, security, and claim control
- [`docs/06-risks-and-open-questions.md`](06-risks-and-open-questions.md) — risk register and decisions requiring measurements or ADRs
- [`docs/07-experimental-ideas.md`](07-experimental-ideas.md) — bounded challenger experiments with promote/continue/kill rules
- [`REVIEW_NOTES.md`](REVIEW_NOTES.md) — findings and changes from the latest technical review

## Current project state and working records

- [`STATUS.md`](STATUS.md) — current iteration, gate evidence, blockers, and next bounded action
- [`adrs/`](../adrs/README.md) — architecture decision records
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

No implementation performance is asserted by these documents. The first coding milestone is Iteration 0 in [`docs/03-iterative-build-plan.md`](03-iterative-build-plan.md): charter, rights/provenance strategy, threat/privacy model, measured regional data audit, and architecture decisions.

<!-- END README.md -->

---

<!-- BEGIN AGENTS.md -->

# AGENTS.md

## Mission

Build and evaluate an experimental open-source earthquake early warning platform that is more scientifically defensible, operationally robust, and feature-complete than the archived GlobalQuake 0.11.0 implementation.

The system is intended to ingest legally accessible real-time seismic and geodetic data, derive causal observations, maintain multiple event hypotheses, estimate evolving source and ground-motion products, issue signed revisioned experimental decisions, and support a cross-platform reference client. It remains experimental until the applicable prospective, independent-review, legal, and operational gates are met.

## Mandatory working method

Work on one bounded milestone in the current iteration from `docs/03-iterative-build-plan.md`.

The following standing lanes may continue across iteration boundaries because stopping them would destroy evidence or security:

- legally permitted raw transport capture and integrity monitoring;
- CI, deterministic replay, gate tooling, and corpus maintenance;
- urgent dependency, credential, signing, and security remediation;
- documentation/schema fixes needed to keep current work reproducible.

Do not start a future scientific feature merely because the current iteration is difficult or blocked.

Before changing code, read:

- `README.md`;
- this file;
- `docs/STATUS.md`, if present;
- `docs/01-direction-and-architecture.md`;
- `docs/02-evaluation-goals.md`;
- `docs/03-iterative-build-plan.md`;
- `docs/04-technical-references.md`;
- `docs/05-licensing-and-governance.md`;
- `docs/06-risks-and-open-questions.md`;
- `docs/07-experimental-ideas.md` when relevant;
- accepted ADRs;
- the latest benchmark, regression, incident, and prospective-scorecard reports.

`docs/FULL_PLAN.md` is generated and non-canonical. Never edit it directly. Regenerate it after canonical planning documents change.

## Evidence hierarchy

Strongest to weakest:

1. locked prospective operation by a frozen candidate lineage;
2. captured-latency replay of original transport payloads and arrival timestamps;
3. modeled-latency replay of historical waveforms using a versioned capture-fitted model;
4. historical scientific replay without a latency claim;
5. registered synthetic/fault-injection tests;
6. component tests and analytical reasoning;
7. code inspection or a visual demo.

A weaker evidence class cannot silently satisfy a stronger gate. Label every result with its evidence class.

Never fabricate:

- benchmark outcomes;
- station inventory or telemetry latency;
- provider permissions or service guarantees;
- reviewed catalog values or phase labels;
- model/data provenance;
- licenses or patent clearance;
- external review, certification, or qualification.

Do not claim improved accuracy, warning time, latency, resource use, reliability, or calibration without a registered paired benchmark on the relevant slices.

Do not weaken a threshold after viewing protected outcomes. Use the gate classes and `pass`, `fail`, or `insufficient evidence` rules in `docs/02`.

A catalog is a versioned reference with uncertainty, not infallible truth. Preserve magnitude scale, channel/metadata epoch, site, processing, model, coefficient, and timing provenance.

If evidence invalidates a planning assumption, do not blindly implement it. Create an ADR describing:

- the contradiction and evidence;
- alternatives;
- scientific and latency consequences;
- licensing/data/patent/security effects;
- migration and compatibility cost;
- registered validation and rollback.

## Gate classes

- **E — Engineering invariant:** a controlled correctness/safety/interoperability/latency property. Must pass once the component exists.
- **R — Research target:** model-selection or scientific target. Report pass, fail, or insufficient evidence.
- **C — Public-candidate gate:** requires the specified prospective exposure and independent review.
- **S — Sentinel metric:** always report; sparse evidence may prevent pass/fail.

Do not present an R or S result as a C qualification.

## Change requirements

Every material change must include, as applicable:

- unit, integration, replay, conformance, fuzz, and failure-mode tests;
- machine-readable evidence and a human-readable report;
- data/model/coefficient/configuration/schema provenance;
- deterministic or tolerance-bounded replay behavior;
- explicit overload, degradation, rollback, and recovery behavior;
- comparison with simple and prior-candidate baselines;
- all registered protected slices and regressions;
- license, provider-terms, patent/FTO, privacy, and security review when boundaries change.

Preserve readers for every released raw-capture, decision-ledger, message, model, coefficient, and configuration format. Never rewrite immutable capture in place.

## Non-negotiable architecture

- Rust production scientific core.
- Modular monolith first; a broker or microservice enters the critical path only after measurement justifies it.
- Narrow sidecars are permitted for raw capture, external distribution, hardware-specific inference, or explicit trust/licensing boundaries.
- Python is restricted to research, training, calibration, offline evaluation, and non-authoritative tools or shadow challengers with bounded interfaces.
- Production inference uses a stable versioned interface selected by benchmark and ADR.
- Raw transport capture is separate from the canonical semantic decision ledger.
- Direct observed-ground-motion processing does not depend on source association.
- Source-product and ground-motion-product fusion are separate.
- Event lifecycle and alert action are separate state machines.
- Full source identity, metadata epoch, units, timing quality, provider, and transport provenance are retained.
- Region-aware latency, velocity, station, magnitude, ground-motion, site, noise, and policy models.
- Multiple scientific tracks remain independently scoreable and visible when they disagree.
- No LLM in picking, association, source/magnitude estimation, ground-motion forecasting, alert policy, or automated protective action.
- The desktop background service remains functional if the UI closes or fails.
- External messages are language-neutral, versioned, signed, idempotent, ordered, expiring, and cancellable.
- No silent unit assumption, ambiguous stream identity, stale-feed masking, unbounded queue, or gap-induced pipeline stall.

## Scientific tracks

The architecture must support:

1. a fast point-source baseline;
2. a direct observed-ground-motion track;
3. a finite-source or line-source track where the hazard/data warrant it;
4. real-time GNSS displacement where available and timely;
5. optional learned challengers that remain independently inspectable.

Not every track blocks the first vertical slice. Each release profile must state which tracks are present, absent, degraded, uncalibrated, or unsupported.

No single model silently becomes authoritative for all regions, instruments, and event sizes.

## Raw data and storage

- Capture original payloads and arrival/session/clock metadata before scientific transformation when provider terms permit.
- Store immutable compressed chunks and content-addressed manifests.
- The decision ledger references raw segments rather than turning every sample into a database event.
- Enforce tiered retention and capacity alarms.
- Do not redistribute captured waveforms, metadata, or provider-derived products without explicit permission.
- Record all excluded or lost exposure; never count capture downtime as quiet successful operation.

## Safety and claim limits

Until the applicable C gates and reviews pass:

- label the system experimental;
- keep automated protective action disabled by default;
- do not claim equivalence to ShakeAlert, JMA, or another official system;
- do not call rupture detection prediction of a future earthquake;
- do not present countdowns as exact;
- expose data age, clock quality, uncertainty, disagreement, and degraded mode;
- preserve update, cancellation, expiry, and finalization semantics;
- recommend official native alerts as primary where available;
- publish known failures and negative results;
- do not infer “zero false-alert rate” from finite exposure.

## Agent continuity

If `STATUS.md` is absent, create it from `docs/templates/STATUS_TEMPLATE.md`.

Use:

- `docs/templates/ADR_TEMPLATE.md` for decisions;
- `docs/templates/EXPERIMENT_RECORD_TEMPLATE.md` for challengers;
- `docs/templates/BENCHMARK_REPORT_TEMPLATE.md` for gates;
- `docs/templates/INCIDENT_REPORT_TEMPLATE.md` for live/shadow failures.

Before ending work, update `docs/STATUS.md` with:

- current iteration and bounded milestone;
- exact gate verdicts and evidence paths;
- blockers and changed risks;
- standing-lane health;
- one next bounded action.

## Definition of done

An iteration or milestone is not complete because code compiles or a demo works. It is complete only when:

- specified deliverables exist and are versioned;
- relevant engineering invariants pass;
- scientific targets have honest verdicts and confidence intervals;
- all registered slices are reported;
- replay/evidence class and clock boundaries are explicit;
- failure, overload, degradation, recovery, and rollback are tested;
- no new license, provider, provenance, patent/FTO, privacy, or security ambiguity is left unrecorded;
- benchmark/regression or decision reports are committed;
- `docs/STATUS.md` identifies the next bounded action;
- canonical documentation changes are followed by `docs/FULL_PLAN.md` regeneration and document validation.

<!-- END AGENTS.md -->

---

<!-- BEGIN GOAL_PROMPT.md -->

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

<!-- END GOAL_PROMPT.md -->

---

<!-- BEGIN docs/01-direction-and-architecture.md -->

# Direction, GlobalQuake Findings, and System Architecture

_Last technical review: 2026-08-12._

## 1. Recommended direction

Do not fork GlobalQuake and gradually rewrite it.

The public GlobalQuake repository is a discontinued historical codebase. Use the last open implementation as:

- a behavioral baseline;
- a product-feature checklist;
- a source of implementation lessons and failure cases;
- a replay comparison target where compatible inputs and outputs can be reconstructed.

Build a clean-room system with these default choices:

- **Real-time production core:** Rust.
- **Initial deployment shape:** a modular monolith for the scientific critical path, plus narrowly scoped sidecars where isolation is intrinsically useful, such as raw-feed capture and external distribution.
- **Research, training, and offline evaluation:** Python.
- **Production model execution:** a versioned inference interface; ONNX Runtime is the first candidate, not an irrevocable dependency. TensorRT or another provider enters only through a benchmarked ADR.
- **Desktop application:** an independent Rust background alert service with a lightweight interface; Tauri 2 with TypeScript/Svelte is the provisional UI choice.
- **Evidence storage:** append-only transport capture plus a canonical decision ledger that references raw segments by hash and offset.
- **Scientific design:** independently scoreable point-source, direct observed-motion, finite-source, and geodetic tracks.
- **External interoperability:** SeedLink, miniSEED, StationXML, FDSN source identifiers, Earthworm where needed, QuakeML/QuakeML-RT adapters, CAP, MQTT, webhooks, and a future licensed-authority adapter where legally available.
- **Regional strategy:** select the first region only after measuring public real-time station coverage, channel types, packetization and transport latency, continuity, metadata quality, provider terms, catalog quality, and available ground-motion truth.

California is an important benchmark region because of ShakeAlert and extensive archives, but it is not automatically the best first region for a system constrained to publicly accessible real-time streams. The initial-region decision is an Iteration 0 ADR, not a premise.

A global monitor may be delivered early, but it must be labeled a lower-confidence fallback. Scientific and alert-policy claims require regional packages containing velocity, station, magnitude, ground-motion, site, noise, and latency models.

## 2. Scope and non-goals

### 2.1 Initial product goal

The first credible product is not a public alert service. It is a reproducible research and shadow-processing platform that can:

1. capture what a public real-time system actually receives;
2. replay it deterministically;
3. compare algorithms on common evidence;
4. emit versioned experimental products and decisions;
5. explain every decision from immutable inputs and revisions;
6. run an instrumented desktop reference client.

### 2.2 Explicit non-goals for early releases

Early releases do not need to:

- claim parity with ShakeAlert, JMA EEW, or another official system;
- issue public-safety recommendations;
- cover the globe with uniform accuracy;
- automate protective equipment;
- solve every M8–9 finite rupture before producing a point-source vertical slice;
- use machine learning in every stage;
- split the system into microservices;
- retain every high-rate raw stream forever;
- expose every internal observation on the public feed.


### 2.3 Objective hierarchy

When objectives conflict, optimize in this order unless an ADR for a specific policy class says otherwise:

1. evidence integrity and absence of silent failure;
2. calibrated event and site-outcome decisions, including cancellation;
3. useful warning lead time and low critical-path latency;
4. availability, graceful degradation, and recoverability;
5. resource efficiency and maintainability;
6. visualization and optional feature breadth.

There is no single “accuracy” number. A faster declaration that materially worsens false-event probability, site calibration, or catastrophic source error is not an improvement. Preserve the Pareto frontier and choose operating points through a registered cost/utility policy.

## 3. What GlobalQuake did well

GlobalQuake demonstrated that public waveforms can support an end-to-end experimental chain:

```text
real-time waveform acquisition
→ station-level detection
→ multi-station association
→ hypocenter search
→ magnitude revision
→ shaking/intensity approximation
→ desktop visualization and alerts
```

Requirements worth retaining include:

- public SeedLink ingestion and FDSN inventory discovery;
- waveform and station-health inspection;
- evolving event revisions rather than one final catalog record;
- uncertainty visualization;
- P- and S-wavefront display;
- lower-frequency observations for larger events;
- event history and replay;
- configurable local alerting;
- a server/client mode;
- accessible global visualization.

These are product and research requirements. They are not evidence that the historical algorithms, protocol, tests, or alert policy are suitable for operational warning.

## 4. GlobalQuake findings that should change the new design

### 4.1 Heuristic station detection is a baseline, not the authority

The historical detector used fixed bands, adaptive averages, and ratio thresholds. This is a useful transparent baseline, but a single threshold set cannot be assumed valid across:

- broadband, short-period, strong-motion, and low-cost instruments;
- different sample rates and response epochs;
- surface, vault, borehole, building, and seafloor installations;
- quiet, coastal, industrial, and urban noise;
- different regional attenuation and source spectra.

The replacement should retain a fast classical causal detector and compare it against one or more learned challengers. Promotion depends on continuous-stream precision, recall, latency, calibration, and failure behavior—not on event-window benchmark accuracy alone.

### 4.2 Stream identity must be complete

Every observation must retain a complete, epoch-aware identity. At minimum:

```text
FDSN source identifier or exact NSLC
provider and endpoint
connection/session identity
stream sequence or resume token
sample start and end timestamps
sample rate and encoding
units and response epoch
component orientation
station coordinates and elevation
packet arrival timestamp
host clock-quality estimate
data-quality and timing flags
```

No cache or route may identify a waveform by network and station alone when location and channel distinguish streams.

### 4.3 Calibration cannot silently collapse to one sensitivity value

The system should preserve original counts and a calibrated representation. It must distinguish:

- complete response information;
- scalar sensitivity only;
- known acceleration, velocity, or displacement channels;
- unknown or inconsistent units;
- response-epoch gaps;
- orientation uncertainty.

The priority real-time path should use a stable, causal, passband-limited correction appropriate to the downstream measurement. It should not perform an unconstrained full deconvolution merely because complete response metadata exist.

### 4.4 Gap handling must be deadline-based

Archival continuity and warning latency are different objectives.

The priority path must:

- use a bounded reorder/jitter window;
- emit explicit gap, duplicate, late, and clock-anomaly records;
- continue after the deadline with degraded quality;
- allow asynchronous archival backfill;
- prevent one missing stream or provider from blocking unrelated stations.

### 4.5 Association must maintain competing hypotheses

A mutable cluster that is repeatedly expanded and merged is inadequate during:

- aftershock sequences;
- swarms;
- near-simultaneous earthquakes;
- teleseismic phase crossings;
- one-sided networks;
- correlated noise bursts;
- growing finite ruptures.

The event layer should support:

```text
hypothesis birth
pick assignment with probability or score
revision
split
merge
source-track attachment
cancellation
retirement/finalization
```

Multiple hypotheses may coexist. A source solution must not erase the assignment uncertainty that produced it.

### 4.6 A point source is necessary but insufficient

A point-source solution is usually the fastest useful source representation. It should not be treated as the only representation.

The architecture must permit:

- **point-source track:** rapid ordinary-event location, origin, and magnitude;
- **direct observed-motion track:** observed acceleration/velocity envelopes and threshold exceedance without requiring a valid source;
- **finite-source track:** evolving rupture geometry for large events;
- **geodetic track:** unsaturated displacement-based large-event constraints where real-time GNSS is available;
- **learned challenger tracks:** optional, independently calibrated, and never allowed to hide disagreement.

### 4.7 Magnitude is an evolving distribution

The system must preserve the time trajectory and diagnostic state of magnitude estimates, including:

- estimator type and validity range;
- contributing stations and observation ages;
- target magnitude scale;
- clipping and saturation flags;
- lower bounds for growing events;
- low-frequency or displacement sufficiency;
- correlation among station estimates;
- disagreement among tracks;
- calibrated interval or ensemble spread.

### 4.8 Fixed polling should not dominate the critical path

Use an event-driven dataflow:

```text
packet arrival
→ normalize available samples
→ update causal observations
→ update relevant hypotheses
→ revise affected source products
→ revise affected shaking products
→ evaluate policy
→ publish revision
```

Periodic loops remain appropriate for health checks, timeouts, retention, and housekeeping. They should not be the normal trigger for new earthquake evidence.

### 4.9 The external protocol must be language-neutral and revision-safe

Do not use Java or Rust object serialization as the public protocol. External messages require:

- stable event and product identifiers;
- explicit schema and semantic versions;
- ordered revisions;
- creation, effective, expiry, and cancellation times;
- provenance and uncertainty;
- idempotent application;
- digital signatures and key identifiers;
- replay protection;
- reconnect and state-recovery behavior.

### 4.10 Alert policy should operate on site outcomes

Magnitude and radius may remain simple fallback criteria. The principal policy input should be the predicted or observed probability of a consequential site outcome, such as:

- MMI threshold exceedance;
- PGA, PGV, or spectral-acceleration exceedance;
- observed threshold crossing nearby;
- estimated lead time;
- solution and data-quality state;
- track agreement or conflict;
- alert cost class.

## 5. Language and runtime decisions

### 5.1 Rust production core

Rust is the default greenfield choice because it combines:

- native throughput and predictable memory use;
- memory-safe parsers and buffers;
- strong types for time, units, source identity, revisions, and uncertainty;
- efficient asynchronous I/O;
- practical C ABI integration with mature seismological libraries;
- Linux and Windows deployment without a managed-runtime dependency;
- a strong basis for fuzzing and supply-chain control.

This is not an assertion that Java is intrinsically too slow. Most warning-time gains will come from telemetry geometry, packetization, bounded buffering, causal windows, association policy, and delivery—not from language replacement alone.

Provisional language comparison:

| Choice | Strengths | Main reason not selected as the greenfield default |
|---|---|---|
| Rust | Native performance, memory safety, strong concurrency/types, practical C FFI, good service and desktop reuse | Smaller seismology ecosystem; requires disciplined FFI and numerical validation |
| C++ | Largest native scientific/SeisComP-adjacent ecosystem, direct FinDer-style integration possibilities | Higher memory/concurrency risk and greater burden for hostile-stream parsers and long-lived services |
| Java | Proven portability and adequate throughput; GlobalQuake baseline already exists | Managed-runtime and historical-code reuse do not offset the benefits of a clean, strongly typed native core |
| Go | Excellent operational simplicity and networking | Garbage collection and a thinner numerical/ML integration ecosystem make it better suited to gateways/tooling than the core scientific path |

Rust remains the selected default, but an ADR may move a narrowly bounded numerical kernel to C/C++/CUDA when a validated implementation or measured benefit warrants it.

### 5.2 Use mature standards libraries where they reduce risk

Before implementing protocol and waveform parsing from scratch, evaluate:

- EarthScope `libslink` for SeedLink clients;
- EarthScope `libmseed` for miniSEED;
- available maintained Rust crates;
- differential tests against a second implementation.

A safe Rust wrapper around a mature Apache-2.0 C library may be preferable to a new parser. The decision must consider conformance, fuzzing, performance, maintenance, portability, and license—not language purity.

### 5.3 Python research boundary

Python is appropriate for:

- SeisBench and picker training;
- PyOcto, GaMMA, Qseek, TEAM, QuakeFlow, and other comparisons;
- waveform and catalog preparation;
- calibration and statistical evaluation;
- simulation and notebooks;
- non-authoritative reporting tools.

A Python process may run a shadow challenger, but the authoritative low-latency path must have explicit resource limits, versioned interfaces, and a production fallback.

### 5.4 Model execution abstraction

Define a production inference trait or service contract that includes:

- model and preprocessing versions;
- input shape and sample-rate contract;
- causal context requirement;
- output semantics and calibration version;
- deterministic/reference execution mode;
- hardware provider;
- maximum batch wait;
- timeout and fallback behavior;
- numerical-equivalence tests.

ONNX Runtime is the initial general-purpose candidate. TensorRT is a later NVIDIA-specific optimization, not the baseline portability contract.

### 5.5 Desktop client

Recommended structure:

```text
Rust background service
├─ signed-feed receiver
├─ event/revision state machine
├─ local clock and feed-health monitor
├─ local alert policy profile
├─ audio, speech, and accessibility engine
├─ automation interface, disabled by default
└─ UI IPC

Tauri desktop UI
├─ alert overlay
├─ map and wavefront rendering
├─ uncertainty and disagreement display
├─ station/waveform diagnostics
└─ replay and scenario tools
```

The background service, not the UI, is the alert endpoint. A closed or crashed UI must not suppress audio, expiry, cancellation, or local automation state.

## 6. Deployment shape: modular monolith first

The architecture is conceptually modular, but the first real-time scientific deployment should avoid a distributed broker between every stage.

Recommended initial process boundaries:

1. **Ingress/capture adapter** — owns or transparently tees the provider connection, assigns the authoritative server-arrival timestamp once, forwards the exact `RawTransportRecord` to the scientific core, and persists it asynchronously. Capture I/O may degrade or drop only with an explicit loss record; it must not delay forwarding.
2. **Scientific core** — modular Rust process containing normalization, station observations, hypothesis management, source tracks, ground-motion products, and policy evaluation with bounded in-process queues.
3. **Distribution gateway** — signs and serves external messages; can be restarted or scaled without changing scientific state.
4. **Reference client service/UI** — independent consumer.

Split a core module into another service only when an ADR demonstrates one of:

- fault containment that cannot be achieved in process;
- independent scaling with measured load;
- hardware isolation, such as a GPU worker;
- separate trust or licensing boundary;
- regional replication requirement;
- a latency-neutral or latency-positive result under failure tests.

A message broker is useful for external fan-out, audit export, and optional workers. It is not presumed necessary inside the earliest scientific critical path.

## 7. Proposed dataflow

```text
                                        ┌───────────────────────────────┐
                                        │ StationXML / source inventory │
                                        │ responses / sites / velocity  │
                                        └──────────────┬────────────────┘
                                                       │
SeedLink 3/4 ─┐                                       ▼
Earthworm ────┼─► transport capture ─► ingest / normalize / quality
miniSEED ─────┤        │                         │
GNSS feeds ───┤        └─► immutable chunks      ├─ calibrated 3-C buffers
OpenEEW/MQTT ─┘              + manifest          ├─ gap/late/duplicate events
                                                  ├─ stream/clock health
                                                  └─ original-count references
                                                            │
                 ┌──────────────────────────────────────────┴───────────────────────────────────┐
                 │                                                                              │
                 ▼                                                                              ▼
       causal phase/feature path                                                   direct strong-motion path
       ├─ classical trigger                                                        ├─ acceleration/velocity envelopes
       ├─ ML P/S picker                                                            ├─ observed threshold crossings
       ├─ polarization/spectral features                                           └─ nearby propagation/nowcast
       └─ pick uncertainty                                                                  │
                 │                                                                          │
                 ▼                                                                          │
       multi-hypothesis association                                                        │
                 │                                                                          │
        ┌────────┴─────────┐                                                                │
        ▼                  ▼                                                                │
 point-source track   finite-source track ◄──── strong-motion spatial features              │
        │                  │                                                                │
        └────────┬─────────┘                                                                │
                 ▼                                                                          │
       source-product manager ◄──── geodetic track                                           │
                 │                                                                          │
                 ▼                                                                          │
       source-based ground-motion forecast                                                    │
                 │                                                                          │
                 └──────────────────────────┬────────────────────────────────────────────────┘
                                            ▼
                              ground-motion product manager
                              ├─ predicted field
                              ├─ observed field
                              ├─ fused field
                              └─ disagreement/uncertainty
                                            │
                                            ▼
                                  probabilistic policy engine
                                            │
                                            ▼
                                 canonical decision ledger
                                            │
                                            ▼
                                  signed distribution gateway
                                   ├─ desktop/reference clients
                                   ├─ CAP / QuakeML adapters
                                   └─ trusted automation APIs
```

The direct observed-motion path bypasses association and source estimation. A source failure may reduce prediction quality, but it must not suppress evidence that strong shaking is already being observed.

## 8. Raw capture and decision ledger

### 8.1 Raw transport capture

**Exact-input rule:** a capture used for captured-latency replay must contain the same timestamped transport records consumed by the scientific core. Two independent connections to the same provider are not equivalent: packetization, reconnect state, timing, and even available records can differ. The ingress path therefore stamps each record once and tees that immutable record to processing and persistence, or uses a transparent capture mechanism proven to observe the core input exactly.

Persistence runs off the forwarding path with a bounded queue and explicit loss accounting. Disk pressure may place capture in a degraded state; it must not silently stall the scientific core. Conversely, a feed observed through a separate comparison connection is labeled provider-monitor evidence, not captured input.

Raw capture records what the system actually received:

- original transport payload;
- provider, endpoint, connection, and session;
- server arrival time from a monitored clock;
- sequence/resume state;
- packet hash and chunk hash;
- parser outcome without rewriting the payload;
- connection gaps and restarts.

Store data in compressed, immutable chunks with manifests and content hashes. A capture segment can be moved between storage tiers without changing its identity.

Do not model each sample as a database event. At the reference stress load of 5,000 three-component 100-sample/s stations with 32-bit samples, uncompressed sample values alone are about 189 TB/year before protocol, indexes, redundancy, and derived products. Retention must be tiered and provider terms may restrict redistribution.

### 8.2 Canonical decision ledger

The ledger records derived, semantically meaningful changes and references raw evidence:

```text
StreamHealthChanged
WaveformGapObserved
PhasePickProposed
PhasePickAccepted
EventHypothesisCreated
PickAssignmentRevised
SourceSolutionPublished
FiniteSourcePublished
GroundMotionProductPublished
AlertDecisionIssued
AlertDecisionUpdated
AlertDecisionCancelled
AlertDecisionExpired
```

Each record includes:

- logical event time and processing time;
- producer version;
- model/configuration/coefficient hashes;
- input record IDs or raw segment references;
- stable entity ID and revision;
- uncertainty and quality state;
- deterministic ordering key.

The canonical decision trace—not incidental thread logs, metrics timestamps, or UI rendering—is the object that deterministic replay must reproduce.

## 9. State machines

Do not mix event lifecycle with alert action.

### 9.1 Event lifecycle

Suggested lifecycle:

```text
tentative → active → stable → finalized → expired
             └──────────────→ cancelled
```

A split or merge creates explicit lineage rather than silently reusing an unrelated identity.

### 9.2 Alert action

Suggested action types:

```text
issue
update
escalate
expand area
downgrade
contract area
cancel
expire
```

An event can remain active while an alert is downgraded, and an alert can expire while the event remains scientifically interesting.

## 10. Scientific product contracts

### 10.1 Source products

Every source product should include:

- source representation type;
- origin time distribution;
- location/depth distribution or ensemble;
- magnitude scale and distribution;
- finite geometry where applicable;
- contributing observations;
- station geometry and residual diagnostics;
- validity region and age;
- known saturation or clipping state;
- product confidence and calibration version.

### 10.2 Ground-motion products

Keep separate products for:

- source-based prediction;
- direct observed shaking;
- fused forecast/nowcast;
- site-adjusted and reference-rock values;
- PGA, PGV, selected SA, and MMI;
- exceedance probabilities and time horizons.

### 10.3 Policy products

A policy decision must identify:

- target location or polygon;
- policy profile and cost class;
- threshold and exceedance probability;
- expected lead time distribution;
- scientific inputs and disagreement;
- decision reason;
- update/cancellation conditions;
- expiry.

## 11. Uncertainty and disagreement

Do not convert every output to a single point estimate too early.

Examples:

```text
Mw median 5.8; 90% interval 5.3–6.4
horizontal 90% credible region
P(MMI ≥ 4 at site) = 0.82
P(PGA ≥ 0.10 g within 20 s) = 0.61
source tracks disagree by 34 km
observed-motion field exceeds source forecast in sector NE
```

Intervals must be evaluated for both coverage and sharpness. An extremely wide interval is not a successful model merely because it covers the reference value.

## 12. Regional packages

A region package should version:

- geographic bounds and network-edge policy;
- eligible stations and providers;
- latency and continuity model;
- 1-D and optional 3-D velocity models;
- station timing corrections;
- phase-picker calibration;
- magnitude scales and conversion policy;
- GMPE/GMICE ensemble;
- site model and uncertainty;
- population/exposure data where policy uses it;
- alert-policy defaults;
- evaluation corpus and scorecard.

A global fallback package should have conservative thresholds and prominently wider uncertainty. It must never inherit a regional scorecard by implication.

## 13. Overload, degradation, and recovery

The system should define priority classes before load testing:

1. capture integrity and current stream health;
2. causal observations and active event hypotheses;
3. active source, ground-motion, and policy revisions;
4. external alert distribution;
5. waveform visualization and historical queries;
6. bulk archive export and decorative analytics.

Under overload, shed or downsample lower classes first. Every degradation must be externally visible and included in the decision ledger. A system that remains connected while silently processing stale data is failed, not healthy.

## 14. No LLM in the decision path

An LLM may assist with:

- drafting post-event reports from a fixed audit trail;
- summarizing benchmark diffs;
- documentation and operator search;
- non-authoritative explanation.

It must not:

- pick phases;
- associate events;
- estimate sources or magnitude;
- forecast shaking;
- select or modify alert policy;
- trigger or suppress an alert;
- control protective equipment.

Any machine-drafted public report requires deterministic source references and human review.

## 15. Architecture success criterion

The architecture is successful when a future developer can answer, from retained evidence:

- What exact data had arrived when this decision was made?
- Which observations and models contributed?
- What alternatives disagreed?
- What uncertainty was communicated?
- How much latency came from each boundary?
- Would the same version make the same canonical decision in replay?
- Which limitation was physical, upstream, scientific, software, or last-mile?

A convincing visualization without those answers is an earthquake monitor, not a defensible EEW platform.

<!-- END docs/01-direction-and-architecture.md -->

---

<!-- BEGIN docs/02-evaluation-goals.md -->

# Evaluation Goals, Acceptance Gates, and Test Corpus

_Last technical review: 2026-08-12._

This document defines how claims are measured. Numbers below are **project targets**, not statements of current performance or external certification requirements. Targets must be frozen before the relevant locked holdout is opened. No single aggregate “accuracy” score is accepted: detection, association, source, magnitude, ground motion, calibration, warning time, false alerts, latency, and reliability are reported separately.

## 1. Gate classes

Every metric must declare one of four gate classes.

| Class | Meaning | Verdict rule |
|---|---|---|
| **E — Engineering invariant** | A correctness, safety, interoperability, or bounded-latency property under controlled conditions | Pass/fail once the component exists; insufficient evidence only when the test fixture itself is unavailable and the blocker is recorded |
| **R — Research target** | A model-selection or scientific-performance target | Pass/fail/insufficient evidence with confidence intervals and registered slices |
| **C — Public-candidate gate** | Evidence required before public experimental alerting or a stronger claim | Pass only with the specified prospective exposure, independent review, and operational evidence |
| **S — Sentinel metric** | Important quantity that may be too rare or context-dependent for a fixed pass threshold | Always report; do not convert sparse evidence into a pass |

A target may change only before holdout unblinding or through an ADR that creates a new evaluation lineage. The old version and threshold remain in the record.

## 2. Evidence classes

Every result must carry one evidence label:

1. **Prospective:** produced by a frozen candidate before the outcome was known.
2. **Captured-latency replay:** original transport payloads replayed with recorded server-arrival times.
3. **Modeled-latency replay:** scientific waveforms replayed with a versioned latency/packetization model fitted to capture data.
4. **Historical scientific replay:** waveforms evaluated for scientific accuracy without a valid latency claim.
5. **Synthetic/fault-injection:** simulated events, altered streams, or injected failures.
6. **Component-only:** isolated algorithm or unit benchmark.

Lower evidence classes may support development but cannot silently satisfy a gate requiring a higher class.

## 3. Exact clocks and latency decomposition

“Detection latency” is not one number. Define the following timestamps:


a. **Reference and sensor times**

\[
\begin{aligned}
t_0 &= \text{reference earthquake origin time}\\
t_{P1} &= \text{reference P arrival at the first eligible usable sensor}\\
t_{I,x} &= \text{time a target site first crosses shaking threshold }x
\end{aligned}
\]

b. **Server pipeline times**

\[
\begin{aligned}
t_{rxP} &= \text{server arrival of the earliest packet containing the evidence at }t_{P1}\\
t_{norm} &= \text{that evidence becomes available to causal algorithms}\\
t_{pick} &= \text{first accepted phase pick used by an event hypothesis}\\
t_{hyp} &= \text{first event hypothesis eligible for source processing}\\
t_{source} &= \text{first published source product}\\
t_{observed} &= \text{first direct observed-motion evidence used by a ground-motion product}\\
t_{gm} &= \text{first published site/field ground-motion product}\\
t_{policy} &= \text{first alert-policy decision for the target}\\
t_{pub} &= \text{signed external message is available to clients}
\end{aligned}
\]

c. **Client times**

\[
\begin{aligned}
t_{client} &= \text{reference client receives and validates the message}\\
t_{visual} &= \text{first warning frame is presented}\\
t_{audio} &= \text{first audible warning sample begins}\\
t_{action} &= \text{first presentation among the enabled actionable modalities}
\end{aligned}
\]

Report at least:

\[
L_{transport}=t_{rxP}-t_{P1}
\]

This includes provider packetization and network transport, not only network transit.

\[
L_{normalize}=t_{norm}-t_{rxP}
\]

\[
L_{pick}=t_{pick}-t_{norm}
\]

\[
L_{associate}=t_{hyp}-t_{pick,last}
\]

where \(t_{pick,last}\) is the receipt/acceptance time of the newest pick causally required by that hypothesis.

\[
L_{source}=t_{source}-t_{hyp}
\]

\[
L_{ground}=t_{gm}-\min(t_{source},t_{observed})
\]


\[
L_{policy}=t_{policy}-t_{gm}
\]

\[
L_{publish}=t_{pub}-t_{policy}
\]

\[
L_{delivery}=t_{client}-t_{pub}
\]

\[
L_{render}=t_{visual}-t_{client},\qquad L_{audio}=t_{audio}-t_{client}
\]

\[
L_{origin\rightarrow action}=t_{action}-t_0
\]

\[
W_x=t_{I,x}-t_{action}
\]

Also report **evidence age at decision**:

\[
A_{evidence}=t_{policy}-\max(\text{sample timestamps used by the decision})
\]

This reveals stale processing even when CPU timers appear fast.

### 3.1 Clock rules

- Use monotonic clocks for durations inside one host.
- Record UTC boundary timestamps and the host’s estimated offset, uncertainty, and synchronization source.
- Instrumented reference clients require monitored clocks. Report visual and audio separately.
- Do not estimate one-way latency as RTT/2 for production clients; internet paths may be asymmetric. For uninstrumented clients report client-local receipt, server-publish time, acknowledgement RTT, and an explicit “one-way decomposition unavailable” flag.
- Reference times such as \(t_0\), \(t_{P1}\), and \(t_{I,x}\) are retrospective and inherit catalog, travel-time, and waveform-processing uncertainty. Preserve that uncertainty.
- The eligible-sensor inventory and “usable” quality rule for \(t_{P1}\) are frozen independently of each event and candidate. Do not choose the fastest successful station after seeing the outcome. Report alternate eligibility rules as sensitivity analyses.

## 4. Workload profiles

Do not publish throughput without a workload definition.

### 4.1 Regional baseline profile

A provisional baseline for early engineering gates:

- 1,000 stations;
- up to three components per station;
- mixed 50, 100, and 200 sample/s streams;
- realistic miniSEED record lengths and compression;
- at least three providers;
- continuous station-health and one active event.

### 4.2 Stress profile

A provisional scale test:

- 5,000 three-component stations at 100 sample/s equivalent;
- multiple providers and reconnects;
- ten concurrent event hypotheses;
- waveform visualization and archive queries intentionally deprioritized;
- one GPU worker failure during an active event.

The stress profile is not a scientific coverage claim. Freeze memory and CPU budgets after Iteration 0 hardware and deployment ADRs.

## 5. Data-plane and computational gates

| ID | Class | Metric | Provisional target |
|---|---|---|---:|
| DP-1 | E | Complete stream identity | Zero silent source-ID/NSLC collisions or metadata-epoch substitutions |
| DP-2 | E | Unsupported calibration | Quarantine or downgrade explicitly; never assume physical units silently |
| DP-3 | E | Reorder buffer | Configurable and bounded; priority-path default initially ≤250 ms |
| DP-4 | E | Gap handling | No indefinite station or provider stall; explicit gap event after deadline |
| DP-5 | E | Duplicate handling | Idempotent packet/sample processing with counted duplicates |
| DP-6 | E | Ingestion overhead | Baseline profile P95 ≤30 ms, P99 ≤100 ms from packet receipt to normalized availability |
| DP-7 | E | Priority backlog | Baseline P99 ≤100 ms; overload state surfaced before stale work is used |
| DP-8 | E | Reference-load stability | 24-hour baseline run without unbounded memory, queue growth, or silent data loss |
| DP-9 | E | Stress-load degradation | Preserve capture, active-event processing, and alert distribution while shedding lower priorities |
| DP-10 | E | Cancellation propagation | P95 ≤2 s after authoritative invalidation reaches the policy layer |
| DP-11 | E | Client publish-to-receipt | Instrumented connected reference clients P95 ≤250 ms, P99 ≤750 ms on the registered network profile |
| DP-12 | E | Client presentation | Visual P95 ≤100 ms; audio P95 ≤150 ms after validated receipt on reference hardware |
| DP-13 | E | Silent failure detection | Critical-stage stall or stale-feed condition surfaced within 30 s; active alert path uses a stricter registered deadline |
| DP-14 | E | Canonical replay | Same pinned platform/input/build/model/config yields identical canonical decision ledger |
| DP-15 | E | Recovery | No event/alert identity loss across restart; registered takeover objective initially ≤2 s |
| DP-16 | C | Shadow availability | Monthly alert-decision availability objective ≥99.5%, with planned/unplanned and upstream/internal causes separated |

For learned inference report separately:

- queue wait;
- preprocessing;
- execution;
- postprocessing;
- timeout/fallback count;
- CPU/GPU equivalence;
- batch size and maximum batch wait.

A kernel-only benchmark cannot satisfy a pipeline gate.

## 6. Phase detection and picking

### 6.1 Registered definitions required before scoring

Define and version:

- causal input window and allowed lookback;
- P and S reference-label protocol;
- accepted-pick threshold and debounce rules;
- station eligibility and component requirements;
- SNR definition, including noise and signal windows and whether it is amplitude-, power-, or characteristic-function based;
- matching tolerance and treatment of multiple analyst picks;
- weak-label versus analyst-label strata.

### 6.2 Provisional research targets

Report by region, station class, surface/borehole, SNR, distance, magnitude, component availability, and noise regime.

| ID | Class | Metric | Target |
|---|---|---|---:|
| PK-1 | R | Causal P arrival-to-accepted-pick delay | Median ≤0.25 s; P95 ≤0.75 s for registered SNR ≥5 stratum |
| PK-2 | R | P-pick absolute error | Median ≤0.10 s; P95 ≤0.35 s for SNR ≥5 |
| PK-3 | R | P-pick recall | ≥98% for SNR ≥5 analyst-label stratum |
| PK-4 | R | P-pick precision | ≥99% for SNR ≥5 analyst-label stratum |
| PK-5 | R | S-pick absolute error | Median ≤0.20 s; P95 ≤0.60 s in eligible data |
| PK-6 | R | Continuous false-pick burden | Report false picks per station-hour and provider-hour; target set after baseline exposure |
| PK-7 | R | Probability calibration | Reliability, Brier/log score, interval coverage, and interval width |
| PK-8 | S | Domain shift | Performance by unseen network, instrument family, and noise regime |

Coverage alone is not enough. A 90% interval must be evaluated for both empirical coverage and sharpness.

## 7. Association and event detection

### 7.1 Event matching protocol

Before scoring, register:

- temporal/spatial candidate windows;
- one-to-one matching algorithm;
- how split, duplicate, and merged hypotheses map to references;
- how catalog incompleteness and blasts are adjudicated;
- what makes an event “in network” or “edge of network”;
- magnitude scale used for stratification;
- alert-eligible versus internal tentative hypotheses.

### 7.2 Provisional targets

| ID | Class | Metric | Target |
|---|---|---|---:|
| AS-1 | R | In-network event recall, reference M≥4.5 | ≥98% |
| AS-2 | R | In-network event recall, reference M≥3.5 | ≥95% |
| AS-3 | S | Missed M≥5 references | Count and investigate every case; zero on the locked historical suite is a target, not prospective proof |
| AS-4 | R | Alert-eligible event precision | ≥99.9% under continuous exposure |
| AS-5 | R | Duplicate public declarations | <1% of matched reference events |
| AS-6 | R | Incorrect event merges | <1% of matched events |
| AS-7 | E/R | Newest required pick to first hypothesis | P95 ≤200 ms after the configured evidence rule is satisfied |
| AS-8 | R | Simultaneous-event matrix recall | ≥95% on the registered separation/time/SNR matrix |
| AS-9 | R | Pick-assignment precision/recall | Report by phase, event density, and network geometry |
| AS-10 | S | Out-of-network/teleseismic behavior | No public site alert unless observed or predicted regional threshold criteria are independently satisfied |
| AS-11 | S | Hypothesis churn | Birth/split/merge/cancel counts per true event and per quiet network-day |

A fixed “fourth pick” metric may be retained as a benchmark slice, but it is not universal evidence sufficiency. The configured evidence rule and geometry must be recorded.

## 8. Location and origin time

Score at:

- first valid source product;
- 5, 10, 20, and 60 s after first accepted P pick;
- final real-time product before archival review.

Report separate strata for in-network, edge, offshore, deep, out-of-network, and one-sided geometry.

| ID | Class | Metric | In-network provisional target |
|---|---|---|---:|
| LO-1 | R | Epicentral error median | ≤5 km |
| LO-2 | R | Epicentral error P90 | ≤12 km |
| LO-3 | R | Epicentral error P95 | ≤20 km |
| LO-4 | R | Origin-time absolute error median | ≤0.25 s |
| LO-5 | R | Origin-time absolute error P95 | ≤0.8 s |
| LO-6 | R | Depth MAE where reference depth is sufficiently constrained | ≤8 km |
| LO-7 | R | 90% horizontal region coverage | 85–95%, with area/sharpness reported |
| LO-8 | R | 90% depth interval coverage | 85–95%, with width reported |
| LO-9 | S | Catastrophic error >100 km | Count must be zero on the alert-eligible locked in-network suite; publish all prospective cases |
| LO-10 | S | Revision stability | Distance and origin jumps between revisions; report alert-impacting jumps separately |

Do not score depth as precise when the reference depth itself is poorly constrained. A default/fixed depth must be explicitly flagged and evaluated as a discrete policy outcome.

## 9. Magnitude

### 9.1 Reference-scale policy

Each region must declare a primary target scale, normally Mw where a timely and credible reviewed estimate exists. Preserve original scales (Mw, ML, Md, mb, etc.). Do not combine them in one error distribution without a registered conversion model and propagated conversion uncertainty.

### 9.2 M3.5–6.5 provisional targets

| ID | Class | Time after first accepted P pick | MAE | Absolute bias |
|---|---|---:|---:|---:|
| MG-1 | R | 3 s | ≤0.50 | ≤0.25 |
| MG-2 | R | 5 s | ≤0.40 | ≤0.20 |
| MG-3 | R | 10 s | ≤0.30 | ≤0.15 |
| MG-4 | R | 30 s | ≤0.20 | ≤0.10 |

Report interval coverage, width, revision volatility, station contribution, and clipping/saturation state at every time.

### 9.3 M≥7 sentinel and research targets

The sample is intrinsically small. Treat these as sentinel/research targets and state the number and diversity of events.

| ID | Class | Metric | Provisional target |
|---|---|---|---:|
| MG-5 | S/R | Underestimation by >1.0 at 20 s | <5% across the registered historical plus synthetic suite; no claim of prospective rate without evidence |
| MG-6 | S/R | Underestimation by >0.7 at 30 s | <5% on the registered suite |
| MG-7 | R | 60-s magnitude MAE | ≤0.30 where a valid target scale exists |
| MG-8 | R | 90% interval calibration | Coverage plus sharpness; 85–95% coverage target |
| MG-9 | E | Unflagged known saturation/clipping | Zero in registered test cases |
| MG-10 | S | Post-alert downward revision | Distribution and action consequences reported |
| MG-11 | S | Time to credible lower bound | Report for every large event |

A point-source P-wave estimator is not expected to meet the large-event targets alone.

## 10. Ground motion and intensity

### 10.1 Reference processing

Ground-motion reference values require a versioned processing pipeline for:

- instrument response;
- filtering and baseline correction;
- component combination;
- PGA, PGV, and SA definitions;
- station/site metadata;
- clipping and quality rejection;
- MMI conversion when used.

Catalog ShakeMaps and felt reports are useful comparisons, but instrumental records are the primary quantitative reference. Population-weighted or continuous-area metrics require a versioned reference field or interpolation model with its uncertainty reported; they are not direct observations at every location.

### 10.2 Provisional targets

| ID | Class | Metric | Target |
|---|---|---|---:|
| GM-1 | R | MMI MAE at eligible recording sites | ≤0.75 |
| GM-2 | R | Observations within ±1 MMI | ≥80% |
| GM-3 | R | MMI≥4 and MMI≥5 discrimination | Report precision, recall, F1, AUPRC, Brier score, and log score; provisional F1 ≥0.85 at registered operating point |
| GM-4 | R | PGA/PGV residual bias | Registered regional tolerance and confidence interval includes zero without relying on an underpowered test |
| GM-5 | R | Probability calibration | Reliability diagrams, calibration slope/intercept, Brier/log score |
| GM-6 | R | Population-weighted missed warnable exposure at MMI≥5 | Provisional ≤10% |
| GM-7 | R | Footprint accuracy | Area- and population-weighted precision/recall by threshold |
| GM-8 | R | Site-model value | Demonstrable paired improvement over no-site baseline without material calibration regression |
| GM-9 | S | Direct-motion versus source-forecast disagreement | Report spatially and over time |
| GM-10 | S | Lead-time-weighted utility | Report for each policy cost profile |

Compare at least:

1. source-based forecast without site correction;
2. source-based forecast with site correction;
3. direct observed-motion nowcast;
4. fused product;
5. simple regional baseline.

F1 alone is not sufficient for a rare threshold event because it ignores probability calibration and the relative costs of late, false, and missed alerts.

## 11. Warning time and opportunity

Report outcomes in two populations:

- **All evaluated sites:** the user-level outcome, including sites where advance warning was physically impossible.
- **Opportunity-conditioned sites:** sites where a frozen reference rule indicates that the available network evidence could have supported advance warning.

### 11.1 Evidence-constrained oracle

There is no unique “earliest physically possible decision.” Define one or more registered oracle rules before evaluation, for example:

- earliest one-station observed threshold evidence;
- earliest four geometrically independent P arrivals;
- earliest evidence meeting the project’s minimum alert reliability rule.

Use the true retrospective source only to calculate wave arrivals and threshold times; use recorded or versioned modeled telemetry and packetization. Publish sensitivity to the oracle rule.

For rule \(r\):

\[
O_{x,r}=t_{I,x}-t_{oracle,r}
\]

A site is opportunity-conditioned for threshold \(x\) and rule \(r\) when \(O_{x,r}\ge3\text{ s}\).

Actual lead:

\[
W_x=t_{I,x}-t_{action}
\]

Retained opportunity, reported only when \(O_{x,r}>0\):

\[
R_{x,r}=W_x/O_{x,r}
\]

Report values above 1 as diagnostic evidence that the oracle rule is not a strict physical ceiling; do not silently clip them.

### 11.2 Provisional targets

| ID | Class | Metric | Target |
|---|---|---|---:|
| WT-1 | R | MMI≥4 opportunity-conditioned recall | ≥90% |
| WT-2 | R | MMI≥5 opportunity-conditioned recall | ≥85% |
| WT-3 | R | Alert ≥3 s before MMI≥4 threshold | ≥80% of MMI≥4 opportunity-conditioned sites under registered rule |
| WT-4 | R | Median retained opportunity | ≥70% under registered rule |
| WT-5 | E | Policy-to-reference-client contribution | P95 ≤250 ms under registered network profile |
| WT-6 | S | Negative or zero warning time | Report explicitly in all-site and opportunity-conditioned populations |
| WT-7 | S | Near-source outcomes | Separate scorecard; never hide behind conditional metrics |

## 12. False-alert taxonomy and rate evidence

Separate:

1. **False event declaration:** no defensible corresponding seismic event or regional observed-shaking episode.
2. **Incorrectly targeted site alert:** a real event exists, but the target remains below the stated threshold and confidence definition.
3. **Over-warning:** the threshold was not crossed, but the calibrated probability at decision time justified the selected policy.
4. **False automation actuation:** protective equipment acts without satisfying the site-specific engineering contract.
5. **Duplicate/churn alert:** repeated or oscillating alerts create avoidable user burden for one event.

Do not call all five “false alerts.” They have different causes and tolerances.

### 12.1 Exposure accounting

Report:

- station-hours and provider-hours;
- regional network-years;
- client-years by policy profile;
- number of threshold opportunities;
- number of events by stratum;
- downtime and excluded intervals with reason.

### 12.2 Candidate gates

A public-candidate release requires:

- a governance-approved maximum rate for each alert/automation class;
- the one-sided 95% upper confidence bound below that maximum;
- a minimum prospective exposure set by ADR;
- no post-outcome tuning of the evaluated candidate lineage;
- complete publication of false, missed, duplicate, cancelled, and late cases;
- independent scientific and operational review.

A useful **research milestone**, not a public-safety qualification, is zero false public event declarations over at least three independent network-years of equivalent exposure with at least one prospective year. With zero events over exposure \(T\), the approximate 95% upper rate is \(3/T\); state that bound rather than “zero rate.”

Site-target false positives must be evaluated as a probability/utility tradeoff, not forced to zero by suppressing useful warnings.

## 13. Required corpus

### 13.1 Historical events

Include, where regionally relevant:

- ordinary in-network M3–5 events;
- shallow damaging M5–7 events;
- offshore and network-edge events;
- deep events;
- M7–9 finite ruptures;
- foreshock/mainshock and mainshock/aftershock sequences;
- swarms;
- concurrent regional and teleseismic events;
- clipped and saturated recordings;
- mixed broadband, short-period, and strong-motion instruments;
- sparse and one-sided station geometries;
- metadata corrections and known clock problems.

### 13.2 Continuous negative exposure

Include long quiet and noisy periods containing:

- traffic and construction;
- quarry and mine blasts;
- weather and wind;
- ocean microseisms;
- station maintenance and calibration pulses;
- sensor pings/spikes;
- duplicated, frozen, or zero-valued streams;
- telemetry corruption and reconnect storms;
- clock jumps and timing-quality degradation;
- teleseisms and large distant earthquakes;
- provider outages and routing changes.

Event-centered windows cannot establish a false-alert rate.

### 13.3 Synthetic and fault injection

Include:

- event pairs and triples over a registered separation/time/magnitude/SNR matrix;
- 10%, 25%, 50%, and 75% station loss;
- correlated provider and geographic loss;
- false-pick bursts and adversarial but physically implausible patterns;
- one-sided and offshore geometry;
- growing unilateral and bilateral ruptures;
- packet delay, recordization change, reorder, duplication, and loss;
- station clock offsets and jumps;
- wrong response, orientation, coordinates, and metadata epoch;
- clipping and dynamic-range exhaustion;
- process, host, storage, network, GPU, and gateway failure;
- signing-key rotation/revocation and stale-message replay;
- client suspend/resume, clock error, and reconnect during an alert.

Synthetic tests establish robustness to registered conditions. They do not prove the natural-event frequency of those conditions.

### 13.4 Split and leakage policy

Use:

- chronological development/test separation;
- event-family and aftershock-cluster grouping;
- leave-network and leave-instrument-family-out tests;
- region-transfer tests;
- separate large-event holdouts;
- no waveform snippets, synthetic derivatives, or near-duplicate event families crossing protected splits;
- a locked final corpus with access log and limited unblinding schedule.

Models pretrained on public datasets must have dataset-overlap checks where feasible.

## 14. Reference data and label policy

### 14.1 Catalogs are references, not perfect truth

For every reference event preserve:

- catalog and event ID;
- access timestamp and product version;
- review status and quality fields;
- original origin, depth, magnitude, and scale;
- later revisions;
- cross-catalog conflicts;
- manual adjudication record when matching is ambiguous.

### 14.2 Picks

Preferred order:

1. analyst-reviewed phase picks;
2. high-quality network picks with stated uncertainty;
3. carefully derived waveform labels under a registered protocol;
4. consensus or catalog-derived weak labels, clearly separated.

Do not compute a high-confidence picker gate on weak labels without a sensitivity analysis.

### 14.3 Ground motion

Use calibrated instrumental records processed by a frozen pipeline. Preserve quality flags, clipping decisions, filter parameters, component rules, and site metadata. Felt reports may support human-impact analysis but are not a substitute for instrumental PGA/PGV/SA truth.

## 15. Determinism and replay equivalence

### 15.1 Raw-capture equivalence

From the first permitted live capture:

- retain original payloads and server-arrival times before scientific processing;
- retain connection/session and clock-quality metadata;
- checksum chunks and manifests;
- never rewrite immutable capture in place.

Replaying a capture through the same pinned code, models, configuration, and platform must reproduce the canonical decision ledger. Divergence is a release-blocking engineering defect unless an accepted ADR narrows the guarantee.

### 15.2 Determinism levels

- **D1 — pinned-platform canonical determinism:** canonical observations, hypotheses, products, and alert decisions are byte-identical. Incidental logs, wall-clock metric timestamps, thread IDs, and storage paths are excluded.
- **D2 — cross-platform decision determinism:** numeric products remain within registered tolerances and lifecycle/policy decisions remain identical outside a declared decision-boundary band.
- **D3 — stochastic challenger reproducibility:** research training can be statistical rather than bitwise, but seeds, data order, environment, and result distributions must be retained.

GPU inference must use deterministic kernels where practical or have a deterministic CPU/reference provider. Every model release requires reference-provider equivalence tests.

### 15.3 Decision-boundary analysis

If small numerical differences can flip an alert:

- define the boundary band before testing;
- count every boundary case;
- report whether hysteresis or calibration would reduce instability;
- never discard cases merely because both outcomes are “close.”

## 16. Statistical rigor

- Report 95% confidence or credible intervals appropriate to the metric.
- Resample the correct independence unit—usually events or continuous time blocks, not station observations treated as independent.
- Use paired evaluation for version comparisons.
- Pre-register primary metrics, secondary metrics, slices, matching, and exclusions.
- Correct or clearly label multiple exploratory comparisons.
- Report effect sizes and interval widths, not only p-values or pass/fail.
- A gate passes only when its conservative bound meets the registered threshold, unless the gate explicitly uses a pointwise engineering maximum.
- Use **insufficient evidence** when sample size cannot support the claim.
- For calibration, score coverage and sharpness; over-wide intervals are not automatically successful.
- For rare rates, use exposure-based Poisson/binomial bounds and state assumptions.
- Large-event claims must state exact event counts, regions, mechanisms, and synthetic contribution.
- Repeated access to a locked holdout creates a new evaluation lineage or invalidates its use as an untouched final test.

## 17. Executable gate contract

Every gate must map to:

```text
gate_id
class
metric definition
corpus and version
registered slices
replay/evidence class
command or workflow
hardware/profile
configuration/model hashes
pass/fail/insufficient-evidence logic
machine-readable result schema
human-readable report path
```

A coding agent or CI must be able to run the workflow without manual reinterpretation. Component tests may close component engineering gates; scientific and end-to-end gates require the declared pipeline scope.

## 18. Reporting requirements

Every benchmark or prospective scorecard must include:

- code commit and build provenance;
- model, preprocessing, calibration, coefficient, and configuration versions;
- corpus version and access state;
- replay/evidence class per result;
- provider and station inventory;
- hardware and inference provider;
- clock definitions and uncertainty;
- queue/batch policies;
- latency distributions at every available boundary;
- aggregate and all registered slices;
- interval estimates and sample sizes;
- reference-data limitations;
- failure examples and decision traces;
- regressions, even when aggregate performance improves;
- comparison with the previous frozen candidate and simple baselines;
- explicit verdict: pass, fail, insufficient evidence, or sentinel-only.

A benchmark report that omits a bad registered slice is invalid, not merely incomplete.

<!-- END docs/02-evaluation-goals.md -->

---

<!-- BEGIN docs/03-iterative-build-plan.md -->

# Iterative Implementation Plan and Goal Prompts

_Last technical review: 2026-08-12._

## 1. Working rules for every iteration

Prepend the following to coding-agent tasks:

```text
Work only on the current bounded milestone in the current iteration. Read README.md, AGENTS.md, STATUS.md, the relevant planning documents, accepted ADRs, and the latest benchmark/regression reports before changing code.

Treat recorded pipeline behavior and registered evidence as the source of truth. Do not fabricate data, permissions, labels, references, or results. Do not claim an accuracy, warning-time, latency, reliability, or resource improvement without a registered paired benchmark on the relevant slices.

Do not weaken a frozen threshold after observing holdout outcomes. Use pass, fail, or insufficient evidence according to docs/02. Report all registered slices, negative results, and regressions.

Prefer the smallest complete vertical change. Every material change includes appropriate tests, structured metrics, provenance, deterministic/tolerance-bounded replay behavior, degradation and rollback behavior, and an updated STATUS.md.

If evidence contradicts a plan assumption, write an ADR. Do not silently redesign the architecture, and do not blindly implement an invalid assumption.

Preserve compatibility readers for released capture, ledger, schema, model, coefficient, and configuration formats. FULL_PLAN.md is generated and must not be edited directly.
```

## 2. Standing lanes

These lanes begin early and continue without authorizing future scientific scope:

1. **Legally permitted capture lane** — raw transport capture, integrity checks, provider-change monitoring, and storage-tier management.
2. **Evidence lane** — deterministic replay, benchmark schemas, CI, corpus versioning, and reference-label maintenance.
3. **Security lane** — dependency and credential remediation, fuzzing, signing infrastructure, and threat-model updates.
4. **Documentation lane** — ADRs, provenance, risks, and generated plan maintenance.

A blocked iteration does not justify starting an unrelated future algorithm.

## 3. Gate and vertical-slice map

| Iteration | Primary evidence/gates |
|---|---|
| 0 | Charter, license strategy, threat model, data/provider audit, region ADR |
| 0.5 | Minimal capture sidecar and measured provider sample, when terms permit |
| 1 | Canonical ledger, deterministic replay, executable gate framework |
| 1.5 | Corpus registry, labels, continuous exposure, capture/replay equivalence |
| 2 | Standards-compliant acquisition, identity, gap/reorder, data-age gates |
| 3 | Causal calibration, component grouping, station-health and quality gates |
| 4 | Classical picker baseline plus selected learned challenger; picker targets |
| 5 | Incremental multi-hypothesis association; event and simultaneous-event targets |
| 6 | Probabilistic point-source location; location targets; Vertical Slice 1 |
| 7 | Time-dependent magnitude baseline/ensemble; magnitude targets |
| 8 | Source-based and direct observed ground motion; Vertical Slice 2 |
| 9 | Finite-source and geodetic large-event tracks; large-event sentinels |
| 10 | Product fusion, alert policy, lifecycle/action semantics, warning-time metrics |
| 11 | Signed external schema and low-latency distribution |
| 12 | Background desktop service and feature-complete reference UI |
| 13 | Reliability, observability, chaos testing, security review preparation |
| 14 | Frozen candidate lineages in prospective shadow operation |
| 15 | Second region, low-cost sensors, DAS, and repeated qualification |

### Vertical Slice 1 — source alert plumbing

After Iteration 6, demonstrate:

```text
recorded waveform
→ causal classical pick
→ multi-event associator
→ point-source location
→ simple explicitly provisional magnitude
→ site distance/arrival calculation
→ policy simulator
→ console/reference-client decision
```

It must emit the complete latency decomposition and canonical decision trace. This is plumbing evidence, not a claim of accurate shaking alerts.

### Vertical Slice 2 — complete scientific decision chain

After Iteration 8, demonstrate:

```text
recorded transport or modeled-latency waveform
→ picks and direct envelopes
→ hypotheses and source products
→ time-dependent magnitude
→ predicted and observed ground-motion products
→ site exceedance probability
→ versioned alert decision
```

Publish the first complete scorecard against simple baselines and the reconstructed GlobalQuake baseline where feasible.

## 4. Iteration 0 — charter, legal boundaries, data reality, and architecture decisions

### Goal

Retire assumptions that could invalidate the project before substantial implementation.

### Deliverables

- project charter, users, non-goals, and claim limits;
- Apache-clean-core versus copyleft-integrated licensing ADR;
- component, model, dataset, coefficient, patent/FTO, and provider inventory;
- first-region data audit;
- initial threat model and privacy model;
- workload and deployment profiles;
- gate registry and metric freeze procedure;
- `STATUS.md` and ADR directory;
- raw-capture feasibility spike plan.

### First-region audit

For each serious candidate region measure or document:

- publicly accessible real-time endpoints and protocol versions;
- station/channel inventory by instrument class and sample rate;
- three-component and strong-motion availability;
- observed packetization and transport-latency distributions;
- continuity, reconnect history, and metadata quality;
- catalog and phase-label quality;
- instrumental ground-motion truth availability;
- real-time GNSS availability;
- provider access, retention, attribution, and redistribution terms;
- expected storage and compute cost;
- region-specific hazard and large-event requirements.

Do not infer “public” or “real time” from an archive endpoint.

### Exit gate

No region is selected until the audit compares at least two plausible choices or records why only one is feasible. The ADR must identify which scientific tracks are possible, degraded, or unavailable from public data.

### Goal prompt

```text
Complete Iteration 0 for the experimental EEW platform.

Create the charter, non-goals, evidence classes, release claims, workload profiles, threat/privacy model, and architecture decision records required by the planning documents. Decide between a permissive clean-room core and an integrated copyleft strategy only after producing a component-and-license inventory that includes code, model weights, datasets, waveform providers, scientific coefficients, and possible patent/FTO concerns.

Perform a measured real-time data audit for at least two plausible first regions. Inventory actual public streams and channels, sample representative traffic, measure packetization and server-arrival latency, document continuity and metadata quality, and record provider terms. Do not assume California is best merely because ShakeAlert operates there.

Choose the first region through an ADR that states which point-source, direct-motion, finite-source, geodetic, and policy goals are supportable with public data. Define the minimum permitted raw-capture spike and storage estimate. Implement no earthquake detector in this iteration.
```

## 5. Iteration 0.5 — minimal raw-feed capture spike

### Goal

Start accumulating irreplaceable transport timing and noise exposure as soon as provider terms permit, without waiting for the scientific pipeline.

### Deliverables

- narrow ingress/capture adapter for one or more audited feeds;
- original payload bytes, connection/session metadata, server-arrival timestamps, clock-quality records, sequence/resume state, and chunk manifests;
- restart/reconnect tests;
- checksums and immutable chunk identity;
- retention and access controls consistent with provider terms;
- one measured storage-rate and packet-latency report.

### Constraints

- No scientific parsing is required beyond what is necessary to identify and validate transport records.
- Capture failure must not be hidden.
- Do not expose or redistribute captured data unless terms explicitly permit it.
- The spike may be replaced later, but its format must remain readable.

### Goal prompt

```text
Build the smallest legally permitted raw transport ingress/capture adapter for the selected region.

Assign the authoritative arrival timestamp once and create an immutable `RawTransportRecord` that can be forwarded to the future core and persisted. Record original packet payloads before scientific transformation, provider/endpoint/session identity, sequence or resume state, clock-quality estimates, reconnects, and integrity manifests. Use compressed immutable chunks and content hashes. Verify restart behavior, duplicate handling, disk-full behavior, explicit loss accounting, and that persistence backpressure cannot silently delay the forwarding path.

Measure the actual byte rate, recordization, data age, and short-term continuity of the sampled feeds. Produce a report that distinguishes provider packetization/transport from local capture overhead. Do not implement phase detection or claim EEW latency.
```

## 6. Iteration 1 — canonical decision ledger, deterministic replay, and executable gates

### Goal

Build the evidence machine before building the earthquake algorithms.

### Deliverables

- virtual/controllable clock;
- raw-capture and miniSEED replay adapters;
- real-time, accelerated, and step modes;
- canonical decision-ledger schema;
- deterministic ordering rules;
- fault-injection framework;
- metric and gate result schemas;
- benchmark report generator;
- initial GlobalQuake behavior adapter or recorded comparison;
- CI test proving pinned-platform canonical determinism.

### Exit gate

A small captured session and a synthetic fixture reproduce identical canonical ledgers across repeated runs. Incidental logs are not part of this guarantee.

### Goal prompt

```text
Build Iteration 1: the deterministic replay and executable-gate foundation.

Define the canonical decision ledger separately from raw waveform capture. Implement a virtual clock and replay engine that can consume byte-exact capture chunks and archive-derived miniSEED, preserving source identity, sample time, arrival time, and evidence class. Support real-time, accelerated, and step execution.

Implement registered fault injection for delay, reorder, duplication, loss, clock error, stream outage, clipping, and concurrent synthetic events. Create machine-readable gate results and human-readable benchmark reports containing commit, configuration, corpus, hardware, replay class, and latency-clock definitions.

Prove pinned-platform determinism for the canonical ledger. Where feasible, construct a GlobalQuake baseline adapter or record enough behavior to compare later stages. Do not implement a new production picker.
```

## 7. Iteration 1.5 — benchmark corpus, reference labels, and scaled continuous capture

### Goal

Create the versioned evidence base used by every scientific choice.

### Deliverables

- historical event registry covering required strata;
- long continuous negative intervals with exposure accounting;
- phase-label protocol and adjudication records;
- ground-motion reference processing pipeline;
- reference-catalog versioning and event-matching rules;
- split/leakage registry and locked holdout access log;
- synthetic concurrent-event and finite-rupture generators;
- productionized ingress/capture adapter and tiered retention;
- captured-latency versus modeled-latency classification;
- capture/replay equivalence report.

### Storage rule

At 5,000 stations × 3 components × 100 samples/s × 4 bytes, sample values alone are about 189 TB/year uncompressed. Define hot, warm, and cold tiers; retain high-value event/noise/failure intervals longer; and never promise indefinite byte-exact retention without a funded budget and provider permission.

### Goal prompt

```text
Build the versioned corpus and scaled capture lane.

Assemble historical event and continuous negative datasets with explicit exposure accounting. Preserve reference catalog versions, magnitude scales, label provenance, ground-motion processing, and event-family grouping. Register matching, SNR, split, exclusion, and holdout-access rules before model selection.

Productionize the authoritative ingress/capture path with tiered retention, integrity monitoring, and provider-compliant access. Prove that the records persisted are the exact timestamped records consumed by the live core; a second independent provider connection does not satisfy this requirement. Demonstrate that replaying a live captured interval through the pinned pipeline reproduces its canonical ledger. Fit and version a packetization/latency model for archive-derived waveforms, but label all such latency results modeled rather than captured.

Implement the registered synthetic and fault-injection generators. Do not begin optimizing a learned detector until the corpus and leakage checks exist.
```

## 8. Iteration 2 — standards-compliant acquisition and normalization

### Goal

Create a loss-aware, identity-safe, bounded-latency waveform data plane.

### Scope

- SeedLink 3 and 4;
- miniSEED 2 and 3;
- FDSN source identifiers and exact NSLC;
- StationXML metadata epochs;
- optional Earthworm input adapter;
- provider and stream data-age monitoring;
- safe parser and protocol conformance.

### Design requirement

Evaluate EarthScope `libslink` and `libmseed` through safe Rust wrappers and compare them with maintained native-Rust candidates. Do not write new complex parsers without a conformance, fuzzing, and differential-testing reason.

### Goal prompt

```text
Implement the production acquisition and normalization layer.

Support the region's required SeedLink and miniSEED versions, full FDSN stream identity, time-dependent StationXML metadata, resumable connections where supported, bounded reordering, explicit gaps/duplicates/late records, and per-stream data-age and timing-quality state.

Evaluate mature standards libraries such as EarthScope libslink and libmseed through safe Rust FFI against maintained Rust alternatives. Choose through an ADR using conformance, fuzzing, performance, portability, maintenance, and license evidence.

Every sample must retain original payload provenance and metadata epoch. Unsupported encodings, units, response, or orientation produce explicit degraded/quarantined states. Meet the registered data-plane gates and prove raw-capture/replay equivalence.
```

## 9. Iteration 3 — causal calibration, components, and station health

### Goal

Produce trustworthy real-time physical observations and explicit quality states.

### Features

- complete three-component grouping and orientation;
- original-count and calibrated representations;
- stable causal filters and resampling;
- passband-limited response correction;
- clipping, stuck, spike, timing, and component-coherence checks;
- adaptive noise statistics;
- provider and station health;
- station eligibility/weight interface.

### Goal prompt

```text
Build the causal waveform calibration and station-health layer.

Group components by full source identity and metadata epoch. Preserve original counts and derive traceable acceleration, velocity, or displacement representations only when the metadata support them. Use stable causal, passband-limited processing appropriate to the downstream feature; do not apply an unstable full response deconvolution in the first-alert path.

Implement clipping, saturation, spikes, stuck channels, clock/timing anomalies, response changes, missing components, orientation uncertainty, adaptive noise, and component-coherence diagnostics. Downstream stages consume explicit quality weights and reasons, not a single enabled flag.

Validate synthetic signals and representative records against at least one independent scientific implementation. Add metadata-epoch and unit-failure tests and meet the station-health engineering gates.
```

## 10. Iteration 4 — causal detection and phase picking

### Goal

Establish a transparent baseline and select a learned challenger only if it improves the registered objective.

### Candidate tracks

1. calibrated classical detector/picker;
2. one strongest learned candidate selected from SeisBench/PhaseNet/EQTransformer-family experiments;
3. optional second learned candidate only when the first comparison leaves a material unresolved question.

Mandating several learned models before establishing the baseline wastes effort and increases leakage risk.

### Goal prompt

```text
Implement and benchmark causal station-level detection and P/S picking.

First build a transparent classical baseline with region/station-class calibration. Then evaluate the strongest justified learned challenger on continuous causal streams. Register input context, SNR, label, matching, threshold, debounce, and station-eligibility rules before tuning.

Score arrival-to-pick delay, pick error, precision, recall, false picks per station-hour, probability calibration and sharpness, resource use, and behavior under missing components, clipping, noisy sites, unseen networks, and changed instruments. Measure total queue, preprocessing, execution, and postprocessing latency.

Export a selected learned model through the production inference interface and verify research/production numerical equivalence. Retain a fast algorithmically independent fallback. Do not choose a model from event-centered window accuracy alone.
```

## 11. Iteration 5 — incremental multi-hypothesis association

### Goal

Associate causal picks without forcing one interpretation during dense or ambiguous sequences.

### Required behavior

- birth, update, split, merge, cancellation, and retirement;
- multiple simultaneous events;
- P and S assignments;
- assignment probabilities/scores;
- teleseismic and blast handling;
- provider/station-quality weighting;
- bounded work and stale-hypothesis expiration;
- stable event lineage.

### Goal prompt

```text
Build an incremental multi-hypothesis phase associator.

Study PyOcto, GaMMA, GLASS3, Qseek, REAL, and the GlobalQuake cluster baseline, but implement against a common streaming interface and the project's license strategy. Adapt catalog-oriented algorithms to causal incremental operation rather than batching an unbounded pick window.

Maintain competing hypotheses with probabilistic or scored pick assignments and explicit split/merge/cancel lineage. Use regional travel times, geometry, provider independence, station health, and bounded compute. Test swarms, aftershocks, near-simultaneous events, teleseismic crossings, false-pick bursts, provider loss, and one-sided geometry.

Score event and pick-assignment precision/recall, duplicate/merge errors, hypothesis latency, churn, and scaling. A fixed station count alone must not make a hypothesis alert eligible.
```

## 12. Iteration 6 — probabilistic point-source location and origin time

### Goal

Produce fast, calibrated point-source products without pretending the location is exact.

### Architecture

- precomputed regional travel times;
- robust coarse-to-fine or octree search;
- station corrections and elevation handling;
- outlier and assignment uncertainty;
- source posterior/ensemble;
- optional slower 3-D refinement;
- global fallback model;
- revision-quality comparison.

### Goal prompt

```text
Implement the probabilistic point-source locator.

Use precomputed regional travel times, robust residual likelihoods, station corrections, pick uncertainty, and a fast bounded search to estimate origin time, latitude, longitude, depth, and uncertainty. Preserve multiple representative solutions when the posterior is multimodal.

Add an independent slower reference/refinement path using a layered or 3-D model and compare against NonLinLoc or another validated locator where licensing permits. A newer revision must not replace an older product merely because it is newer; compare quality, consistency, uncertainty, and downstream effect.

Score error, posterior coverage and sharpness, catastrophic failures, revision jumps, and edge/offshore/deep behavior. Complete Vertical Slice 1 using an explicitly provisional magnitude and policy simulator.
```

## 13. Iteration 7 — time-dependent magnitude products

### Goal

Build a calibrated magnitude trajectory from multiple observations without double-counting correlated evidence.

### Candidate observations

- P-wave displacement and characteristic period features;
- peak velocity and acceleration;
- spectral amplitudes across causal windows;
- local/regional magnitude relations;
- lower-frequency energy;
- strong-motion dynamic range;
- displacement and GNSS in later tracks.

### Goal prompt

```text
Build time-dependent magnitude products.

Implement simple regional magnitude baselines first, then a calibrated ensemble of independently valid observations. Preserve target scale, observation age, distance, sensor type, frequency band, station correlation, clipping, saturation, and estimator validity. Do not convert many correlated station values into false confidence.

Emit a magnitude distribution or representative ensemble, lower-bound state for growing events, and explicit insufficiency/saturation flags. Score the complete time trajectory at registered times, interval coverage and sharpness, bias, revision volatility, domain shift, and catastrophic underestimation.

Keep M≥7 results evidence-limited and state the exact historical and synthetic event counts. Do not optimize only the final catalog-like magnitude.
```

## 14. Iteration 8 — source-based forecast and direct observed-motion nowcast

### Goal

Estimate site shaking through two independent paths and create the first complete scientific decision chain.

### Tracks

1. source-based GMPE/GMICE forecast with source uncertainty;
2. direct observed acceleration/velocity envelope nowcast that bypasses association;
3. site/reference-rock adjustment;
4. fused product preserving disagreement;
5. simple regional baseline.

### Goal prompt

```text
Build the ground-motion and intensity layer with independent predicted and observed paths.

From evolving source products, calculate probabilistic PGA, PGV, selected spectral acceleration, and MMI using a versioned regional model ensemble and source/path/site uncertainty. Implement a simple no-site baseline and a site-adjusted product.

Separately process live strong-motion envelopes and threshold observations without requiring an associated earthquake or valid source. Use this direct path to produce observed-motion products and a bounded nearby nowcast. It avoids source-magnitude saturation but can still clip, lose telemetry, or have poor geometry; expose those states.

Fuse predicted and observed products only at the ground-motion product manager, retaining provenance and disagreement. Validate against frozen instrumental processing, not only catalog ShakeMaps. Complete Vertical Slice 2 and publish the full scorecard.
```

## 15. Iteration 9 — finite-source and geodetic large-event tracks

### Goal

Reduce point-source saturation and spatial misrepresentation during large ruptures.

### Goal prompt

```text
Add clean-room finite-source and geodetic challenger tracks.

Implement an evolving line/finite-source estimator from strong-motion spatial patterns using published scientific descriptions and the project's license/FTO rules. Emit rupture centroid, length, strike, growth, uncertainty, contributing observations, and revision lineage.

Add a real-time GNSS interface and displacement-based large-event magnitude/finite-fault product where the selected region has sufficiently timely data. Keep it explicitly unavailable or low-weight when data age, geometry, or quality are inadequate.

Test historical and synthetic unilateral/bilateral ruptures, offshore events, sparse geometry, clipping, provider loss, and concurrent earthquakes. Score time to useful geometry, magnitude saturation, rupture error, ground-motion benefit, and alert effect. Point-source, finite-source, and geodetic products remain separately inspectable.
```

## 16. Iteration 10 — product fusion, event lifecycle, and alert policy

### Goal

Turn scientific products into stable, auditable, cost-aware decisions without hiding disagreement.

### Separate state machines

Event lifecycle:

```text
tentative → active → stable → finalized → expired
             └──────────────→ cancelled
```

Alert actions:

```text
issue | update | escalate | expand | downgrade | contract | cancel | expire
```

### Goal prompt

```text
Build source/ground-motion product management and the probabilistic alert-policy engine.

Do not collapse all source tracks into one unexplained estimate. Preserve track products and combine them through registered reliability/calibration rules. Ground-motion fusion combines source-based forecasts and direct observed products while exposing conflicts.

Implement separate event-lifecycle and alert-action state machines. Policy decisions operate primarily on site or area exceedance probability, expected lead time, data/source quality, disagreement, and policy cost class—not only magnitude and distance. Keep human-notification and automation profiles separate.

Record every decision input, threshold, probability, model/configuration version, reason, update condition, and expiry. Use hysteresis that is measured against missed escalation and churn. Score warning time, calibration, false/missed/duplicate outcomes, utility, and revision stability.
```

## 17. Iteration 11 — versioned signed external messages and distribution

### Goal

Create an open, secure, language-neutral feed without inserting avoidable distributed-system latency into the scientific core.

### Suggested components

- canonical Protobuf or equivalently versioned binary schemas;
- WebSocket as the baseline public/reference-client transport;
- optional QUIC or gRPC after benchmark;
- CAP and QuakeML/QuakeML-RT adapters;
- MQTT/webhooks for local integrations;
- broker/fan-out layer only where measured scale or isolation requires it.

### Goal prompt

```text
Design and implement the signed external EEW product and alert protocol.

Define stable IDs, ordered revisions, lifecycle/action semantics, creation/effective/expiry times, provenance, uncertainty, and idempotent application for event, source, finite-source, ground-motion, alert, cancellation, health, and system-status messages. Version both syntax and semantics.

Provide digital signatures, key identifiers, rotation/revocation, replay protection, schema negotiation, bounded queues, heartbeat/data-age state, reconnect, snapshot/catch-up, and stale-state expiry. A client must never interpret an old revision as a new event or retain an expired alert after disconnection.

Implement the simplest low-latency reference transport first. Add CAP, QuakeML, MQTT, and webhook adapters without making them the internal model. Benchmark publication, delivery, reconnect storms, fan-out, and failover before adding a broker to the critical path.
```

## 18. Iteration 12 — desktop background service and reference UI

### Goal

Deliver a robust end-user reference client comparable in function to mature EEW displays while preserving uncertainty and system health.

### Required feature families

- persistent background alert service;
- validated signed-feed state machine;
- visual and audio warning measured separately;
- spoken warning and accessible controls;
- saved locations and policy profiles;
- predicted and observed PGA/PGV/SA/MMI;
- P/S wavefront and arrival ranges with uncertainty;
- source region and finite rupture;
- solution disagreement and revisions;
- feed, provider, station, and data-age health;
- event history, replay, and scenario mode;
- waveform/spectrogram diagnostics;
- official/partner/experimental provenance labels;
- high contrast, large text, keyboard, screen reader, and reduced-motion support;
- authenticated local automation API disabled by default.

### Goal prompt

```text
Build the cross-platform desktop background service and reference UI.

The Rust service receives and validates signed revisions, maintains event/alert state, monitors local and server clocks, applies the selected local policy, starts audio/speech, handles cancellation/expiry, and remains active when the UI is closed or fails.

Implement the registered alert, map, waveform, uncertainty, rupture, ground-motion, revision, source-provenance, replay, scenario, health, and accessibility features. Optimize the actionable warning path before decorative rendering. Measure client receipt, visual presentation, and audio start separately.

Test startup, update, suspend/resume, sleep/wake, multiple monitors, audio-device loss, minimized operation, offline/stale state, clock error, schema mismatch, signing-key changes, reconnect during alert, and UI crash while the service remains active.
```

## 19. Iteration 13 — reliability, observability, security, and chaos qualification

### Goal

Demonstrate bounded failure behavior. Security and observability begin earlier; this iteration integrates and qualifies them.

### Goal prompt

```text
Qualify the system for continuous prospective shadow operation.

Add or complete redundant processing where justified, durable state recovery, signed model/configuration rollout, least-privilege identities, secret management, secure updates, SBOM/provenance, key-compromise response, and explicit degraded modes. Do not introduce a distributed broker merely to satisfy a diagram.

Instrument every latency boundary, queue, provider, stream, station, model, hypothesis, source track, ground-motion product, policy decision, gateway, and reference client. Alert on stale data, clock drift, pick-rate anomalies, model divergence, resource exhaustion, capture loss, and silent client disconnection.

Run chaos tests during quiet and active-event replay: process/host/storage/GPU failure, network partitions, provider storms, corrupted model/configuration, disk pressure, signing-key rotation/revocation, malformed input, replayed messages, and restart during alert. Meet recovery, availability, and silent-failure engineering gates and prepare independent review materials.
```

## 20. Iteration 14 — prospective shadow operation with frozen candidate lineages

### Goal

Measure generalization on future data without freezing all development for years.

### Candidate-lineage rule

- A candidate version is frozen before prospective exposure.
- New development creates a new lineage or successor candidate.
- Old and new candidates run side by side.
- Outcomes do not retroactively alter the evaluated version.
- Exposure is attributed only to the exact version/configuration/policy that produced it.

### Goal prompt

```text
Operate one or more frozen candidate lineages in prospective shadow mode.

Record every input, health state, hypothesis, source/ground-motion product, decision, suppressed decision, cancellation, delivery, and failure. Match outcomes to versioned reviewed catalogs and frozen instrumental ground-motion processing when they become available.

Produce automated event, site, regional, monthly, and exposure-based scorecards. Do not manually reinterpret failures or tune a frozen candidate after an event. Improvements become a new version evaluated prospectively alongside the prior version.

Accumulate the registered minimum exposure, publish negative results and known failure regimes, obtain independent scientific/security/operations review, and apply the public-candidate confidence-bound rules. No public or automated-protective claim follows merely from a long clean dashboard period.
```

## 21. Iteration 15 — regional expansion, low-cost sensors, and DAS

### Goal

Expand only after the first regional package and evidence process are stable.

### Goal prompt

```text
Add a second region and additional sensor classes without transferring unverified confidence.

Create a versioned regional package covering provider/latency model, station corrections, velocity, picker calibration, magnitude scale, ground-motion/site models, policy defaults, and evaluation corpus. Repeat the gate suite and prospective process; do not inherit the first region's scorecard.

Add low-cost accelerometers only through device-class-specific timing, calibration, noise, trust, privacy, and legal models. Add DAS through edge processing that emits coherent picks, grouped quality, envelopes, geometry, and selected snippets. Model adjacent-channel correlation and cable coupling explicitly; never count channels as independent stations.

Before hardware partnerships, simulate the region-specific warning-time ceiling. Measure end-to-end gain, including interrogator/edge processing and transport, rather than assuming the cable geometry automatically yields useful warning.
```

## 22. Iteration completion checklist

An iteration closes only when:

- deliverables exist and are versioned;
- relevant engineering invariants pass;
- research targets have pass/fail/insufficient-evidence verdicts;
- all registered slices are reported;
- replay class and clock definitions are explicit;
- failure/degraded/recovery behavior is tested;
- provenance, license, patent/FTO, security, and risk records are current;
- benchmark and regression reports are committed;
- `STATUS.md` names one next bounded action;
- canonical document changes are followed by regeneration of `FULL_PLAN.md`.

<!-- END docs/03-iterative-build-plan.md -->

---

<!-- BEGIN docs/04-technical-references.md -->

# Technical References

_Last reference review: 2026-08-12._

This is a reading, benchmarking, and interoperability list. Inclusion does **not** imply that code, model weights, data, or scientific coefficients may be copied into this project. Record exact version, commit, license, provider terms, and review date before reuse.

## 1. How to use this list

Classify each reference as one or more of:

- **Normative standard** — implement and test conformance.
- **Operational evidence** — study real failure modes and evaluation methods.
- **Scientific method** — reproduce from the paper under the chosen license/FTO strategy.
- **Reference implementation** — differential-test or integrate if compatible.
- **Research challenger** — evaluate offline or in shadow; do not assume production suitability.
- **Product/UI reference** — study behavior and human factors, not scientific authority.

For every imported dependency or model, update the machine-readable provenance inventory described in `docs/05`.

## 2. Normative waveform, metadata, and alert standards

### 2.1 FDSN SeedLink 4

- [FDSN SeedLink documentation](https://docs.fdsn.org/projects/seedlink/en/latest/)
- [SeedLink 4 protocol](https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html)
- [Protocol versions](https://docs.fdsn.org/projects/seedlink/en/latest/versions.html)

Use for:

- real-time seismic transport;
- stream selection and source identity;
- resumable requests and sequence handling;
- protocol negotiation and authentication/TLS capabilities;
- conformance fixtures for v3/v4 interoperability.

Do not infer:

- that every provider supports every v4 feature;
- that a real-time feed guarantees continuity or low latency;
- that server timestamps equal sensor availability time.

### 2.2 FDSN miniSEED 3

- [miniSEED 3 specification](https://docs.fdsn.org/projects/miniseed3/en/latest/)
- [Background and changes from miniSEED 2](https://docs.fdsn.org/projects/miniseed3/en/latest/background.html)

Use for:

- waveform records and other time-series payloads;
- FDSN source identifiers;
- nanosecond time representation;
- data quality, CRC, extra headers, and provenance fields;
- parser, encoder, and corpus-format tests.

Maintain miniSEED 2 compatibility where required by providers and historical corpora.

### 2.3 FDSN StationXML 1.2

- [StationXML documentation](https://docs.fdsn.org/projects/stationxml/en/latest/)
- [Overview and version changes](https://docs.fdsn.org/projects/stationxml/en/latest/overview.html)

Use for:

- network, station, location, and channel epochs;
- coordinates, orientation, sample rates, response, and sensitivity;
- provenance and time-dependent metadata.

Test metadata-epoch boundaries. “Latest metadata” is not valid for historical waveform interpretation.

### 2.4 FDSN Source Identifiers

- [FDSN Source Identifiers specification](https://docs.fdsn.org/projects/source-identifiers/en/latest/)

Use the current source-identifier specification. Store exact identifiers while retaining interoperable NSLC fields when older systems require them.

### 2.5 QuakeML and QuakeML-RT

- [QuakeML project](https://quake.ethz.ch/quakeml/)
- [SED-EEW documentation](https://docs.gempa.de/sed-eew/current/)

Use for:

- event/source interchange;
- compatibility with SeisComP/SED tooling;
- external adapters and historical catalogs.

Do not make QuakeML the internal streaming state model if it cannot express the project’s revision, uncertainty, and alert-policy semantics without loss.

### 2.6 Common Alerting Protocol 1.2

- [OASIS CAP 1.2 standard page](https://www.oasis-open.org/standard/cap/)
- [CAP 1.2 specification](https://docs.oasis-open.org/emergency/cap/v1.2/CAP-v1.2.html)

Use for:

- all-hazard alert interoperability;
- geographic targeting;
- update and cancellation references;
- public-facing gateway adapters.

CAP is an external dissemination format, not the canonical scientific product schema.

## 3. Maintained parsing and transport libraries

### 3.1 EarthScope `libslink`

- [Repository](https://github.com/EarthScope/libslink)
- [Documentation](https://earthscope.github.io/libslink/)

Use for:

- a mature SeedLink v4 and earlier client implementation;
- differential tests and conformance fixtures;
- a possible safe Rust FFI wrapper.

Current repository licensing is Apache-2.0, but record the exact release and dependency tree before integration.

### 3.2 EarthScope `libmseed`

- [Repository](https://github.com/EarthScope/libmseed)
- [Documentation](https://earthscope.github.io/libmseed/)

Use for:

- mature miniSEED 2/3 parsing and writing;
- differential and fuzz testing;
- a possible safe Rust FFI wrapper.

### 3.3 ObsPy

- [Repository](https://github.com/obspy/obspy)
- [Documentation](https://docs.obspy.org/)

Use for:

- offline reference waveform processing;
- StationXML/miniSEED interoperability;
- travel-time, filtering, and response-processing comparisons;
- corpus preparation and scientific validation.

Do not place an unconstrained ObsPy environment in the authoritative low-latency path.

## 4. Real-time providers and data-quality references

### 4.1 EarthScope SeedLink service

- [Service documentation](https://docs.earthscope.org/service/seedlink)
- [EarthScope service hub](https://service.earthscope.org/)

Use for:

- public real-time feed experiments;
- v3/v4/WebSocket interoperability;
- latency, continuity, reconnect, and provider-change measurement.

The provider explicitly documents that its internal latency is normally low but that continuity is not guaranteed. Treat measured behavior and provider terms as versioned evidence.

### 4.2 EarthScope MUSTANG metrics

- [MUSTANG services](https://service.earthscope.org/mustang/)
- [Example `max_range` metric](https://service.earthscope.org/mustang/metrics/docs/1/desc/max_range/)

Use for:

- historical station-quality features;
- spikes, gaps, timing, amplitude, and availability context;
- station-selection priors and offline quality audits.

Do not treat daily archive QA as a substitute for live station-health monitoring.

### 4.3 Regional provider audit

For the selected region, maintain a living list of:

- real-time endpoints;
- protocol/version;
- public versus restricted channels;
- station inventory and instrument class;
- packetization/latency measurements;
- continuity and maintenance history;
- terms, attribution, and redistribution limits;
- service announcements and endpoint migrations.

This repository must not hard-code a provider conclusion that has not been remeasured.

## 5. Operational EEW systems and evaluation evidence

### 5.1 ShakeAlert operational performance

- [Status and performance of ShakeAlert, 2019–2023](https://www.usgs.gov/publications/status-and-performance-shakealertr-earthquake-early-warning-system-2019-2023)
- [Testing ShakeAlert with synthesized earthquakes](https://www.usgs.gov/publications/testing-shakealert-earthquake-early-warning-system-using-synthesized-earthquake)
- [Limits of EEW accuracy and alerting strategy](https://www.usgs.gov/publications/limits-earthquake-early-warning-accuracy-and-best-alerting-strategy)
- [Revised technical implementation plan](https://www.usgs.gov/media/files/revised-technical-implementation-plan-shakealert-system)

Use for:

- operational failure taxonomies;
- network-edge and out-of-network events;
- paired/concurrent-event testing;
- source, finite-fault, and observed-ground-motion complementarity;
- site-alert tradeoffs and warning-time evaluation;
- distinguishing algorithm latency from sensor geometry and telemetry.

Do not use published ShakeAlert results as evidence that this public-feed project will have comparable inputs or outcomes.

### 5.2 EPIC, FinDer, PLUM, and geodetic tracks

Study official ShakeAlert technical descriptions and primary papers for the different failure modes of:

- rapid point-source estimation;
- finite-source estimation;
- direct observed-ground-motion propagation;
- GNSS/peak-ground-displacement large-event estimation.

The architectural lesson is complementary tracks and explicit aggregation—not copying a name or assuming access to operational implementations.

### 5.3 Japan Meteorological Agency EEW

- [JMA EEW overview](https://www.jma.go.jp/jma/en/Activities/eew.html)

Use for:

- public-warning semantics;
- near-source limitations;
- revision behavior;
- nationwide dissemination and human-factors comparison.

Official algorithms, data access, and operational infrastructure differ substantially from public SeedLink processing.

## 6. Mature seismic operations frameworks

### 6.1 Earthworm

- [Earthworm repository](https://gitlab.com/seismic-software/earthworm)

Use for:

- long-running acquisition and processing modules;
- typed messaging/ring patterns;
- process isolation and health monitoring;
- interoperability with regional networks.

Study its operational principles; do not reproduce legacy process boundaries without measuring modern in-process alternatives.

### 6.2 SeisComP

- [SeisComP repositories](https://github.com/SeisComP)
- [Documentation](https://docs.seiscomp.de/)

Use for:

- station inventory and acquisition;
- messaging and automatic processing;
- event/location workflows;
- analyst and operational architecture.

License strategy is material; verify the exact component and version.

### 6.3 SED-EEW SeisComP contributions

- [Repository](https://github.com/SED-EEW/SED-EEW-SeisComP-contributions)
- [Documentation](https://docs.gempa.de/sed-eew/current/)

Use for:

- ground-motion envelopes;
- Virtual Seismologist and FinDer integration patterns;
- dissemination, logs, and EEW-specific SeisComP modules.

Treat as a reference or copyleft-integrated option according to the selected license strategy.

### 6.4 PRESTo

- [Project site](https://www.prestoews.org/)

Use for:

- an integrated regional EEW application;
- SeedLink acquisition, rapid location, magnitude/damage products, and desktop display;
- historical architectural comparisons.

Check project activity, dependencies, and license before reuse.

### 6.5 GlobalQuake 0.11.0

- [Archived repository](https://github.com/xspanger3770/GlobalQuake)

Use for:

- a public-waveform-to-desktop baseline;
- feature inventory;
- heuristic detector, clustering, locator, magnitude, and client behavior;
- known failure modes and replay comparisons.

The open repository is historical. Do not assume post-1.0 proprietary behavior from the archived code.

## 7. Picking and waveform representation

### 7.1 SeisBench

- [Repository](https://github.com/seisbench/seisbench)
- [Documentation](https://seisbench.readthedocs.io/)
- [Reference paper](https://doi.org/10.1785/0220210324)

Use for:

- common model/dataset interfaces;
- picker benchmarks and training;
- PhaseNet/EQTransformer-family models;
- stream and association examples;
- DAS research support.

### 7.2 PhaseNet

- [Paper](https://doi.org/10.1093/gji/ggy423)
- [Reference repository](https://github.com/AI4EPS/PhaseNet)

Use for:

- P/S/noise probabilities;
- a strong learned picking baseline;
- causal adaptation experiments.

Published catalog or fixed-window performance does not establish the project’s causal arrival-to-output latency or continuous false-pick burden.

### 7.3 EQTransformer

- [Repository](https://github.com/smousavi05/EQTransformer)
- [Paper](https://doi.org/10.1038/s41467-020-17591-w)

Use for:

- joint detection and phase picking;
- uncertainty-aware model outputs;
- a learned challenger.

Verify model/data licenses and causal-window behavior.

### 7.4 Deep denoising and self-supervised models

Use SeisBench and primary papers to evaluate denoising or pretraining only as registered challengers. Denoising can shift phase onset and create confident artifacts; benchmark pick timing and false positives after the complete preprocessing chain.

## 8. Association and location

### 8.1 PyOcto

- [Repository](https://github.com/yetinam/pyocto)
- [Paper](https://seismica.library.mcgill.ca/article/view/1130)

Use for:

- high-throughput four-dimensional phase association;
- dense-sequence benchmarks;
- comparison with GaMMA and REAL;
- algorithmic ideas for bounded space-time partitioning.

Its catalog-oriented defaults require adaptation and causal evaluation.

### 8.2 GaMMA

- [Repository](https://github.com/AI4EPS/GaMMA)
- [Paper](https://doi.org/10.1029/2021JB023249)

Use for:

- probabilistic association using arrival time and amplitude;
- mixture-model formulations;
- a benchmark against a multi-hypothesis streaming implementation.

### 8.3 USGS NEIC GLASS3

- [USGS software page](https://www.usgs.gov/software/neic-glass3)
- [Documentation](https://usgs.github.io/neic-glass3/html/index.html)

Use for:

- continuous multi-scale association;
- Bayesian stacking and travel-time lookup;
- graph/in-memory architecture;
- variable station-density and global-network handling.

### 8.4 Qseek

- [Documentation](https://pyrocko.github.io/qseek/)
- [Repository](https://github.com/pyrocko/qseek)

Use for:

- real-time SeedLink processing;
- SeisBench pickers;
- migration/stacking and octree search;
- station corrections and 1-D/3-D travel-time models;
- a modern architectural comparison to GlobalQuake.

### 8.5 REAL

- [Repository](https://github.com/Dal-mzhang/REAL)
- [Paper](https://doi.org/10.1785/0220190059)

Use for:

- rapid association/location concepts;
- a benchmark in regional settings.

### 8.6 NonLinLoc

- [Reference site](https://alomax.free.fr/nlloc/)
- [Public repository mirror](https://github.com/ut-beg-texnet/NonLinLoc)

Use for:

- probabilistic nonlinear location;
- 1-D and 3-D travel-time grids;
- uncertainty and multimodality reference;
- secondary/refinement benchmarks.

### 8.7 ObsPy TauP

- [TauP documentation](https://docs.obspy.org/packages/obspy.taup.html)

Use for:

- global 1-D travel-time reference calculations;
- test-oracle comparisons;
- fallback model development.

## 9. Magnitude, large events, and end-to-end learned models

### 9.1 TEAM

- [Repository](https://github.com/yetinam/TEAM)
- [TEAM paper](https://doi.org/10.1093/gji/ggaa609)
- [TEAM-LM paper](https://doi.org/10.1093/gji/ggab139)

Use for:

- probabilistic real-time PGA prediction;
- time-dependent magnitude and location evaluation;
- dataset and warning-time methodology;
- an end-to-end challenger track.

The repository identifies itself as research software; do not make it the sole production path without independent causal and regional qualification.

### 9.2 FinDer literature

- [Original FinDer paper](https://doi.org/10.1111/j.1365-246X.2012.05657.x)
- [SED `scfinder` documentation](https://docs.gempa.de/sed-eew/current/apps/scfinder.html)

Use for:

- spatial-template finite-source concepts;
- evolving line-source length and strike;
- large-event magnitude-saturation mitigation.

Implementation access, license, and possible patent/FTO status require explicit review. A clean-room research implementation may be appropriate.

### 9.3 G-FAST / G-larmS and real-time GNSS

- [G-FAST/G-larmS performance paper](https://doi.org/10.1029/2018JB016935)

Use for:

- peak-ground-displacement magnitude;
- real-time GNSS finite-fault estimates;
- large-event source and ground-motion improvement;
- geodetic timing/quality requirements.

### 9.4 QuakeFlow

- [Repository](https://github.com/AI4EPS/QuakeFlow)

Use for:

- integrated PhaseNet, GaMMA, EQNet, ADLoc, and catalog pipelines;
- dataset preparation and California workflows;
- reproducible ML seismology experiments.

Much of the framework targets catalog generation rather than strict EEW latency; adapt only through measured experiments.

## 10. Ground-motion, intensity, and site response

### 10.1 USGS ShakeMap

- [Repository](https://code.usgs.gov/ghsc/esi/shakemap)
- [Documentation](https://ghsc.code-pages.usgs.gov/esi/shakemap/manual4_0/)

Use for:

- fusion of instrumental observations and GMPE predictions;
- PGA, PGV, spectral acceleration, and MMI;
- site correction and uncertainty concepts;
- reference processing and map formats.

Catalog ShakeMap products are post-event references, not necessarily low-latency truth.

### 10.2 OpenQuake Engine / hazardlib

- [Repository](https://github.com/gem/oq-engine)
- [hazardlib documentation](https://docs.openquake.org/oq-engine/latest/manual/api-reference/hazardlib.html)

Use for:

- broad GMPE and rupture-model references;
- offline verification and regional model selection;
- uncertainty and logic-tree concepts.

The license may influence whether it is linked, invoked, or used only for offline validation.

### 10.3 PLUM and direct observed-motion methods

Use the ShakeAlert synthesized-testing literature and primary PLUM papers to study:

- observed ground-motion propagation without a source solution;
- speed/robustness during source-estimation failure;
- limits caused by station spacing, wavefield direction, and over-warning.

A direct-motion track avoids source-magnitude saturation; it does **not** avoid sensor clipping, telemetry loss, or sparse coverage.

### 10.4 Site terms and ambient noise

Use Vs30, published regional amplification models, station residuals, and HVSR only with explicit validation. HVSR is a candidate feature, not a direct guarantee of earthquake amplification at every frequency and intensity.

## 11. Low-cost sensors and community networks

### 11.1 OpenEEW

- [Main repository](https://github.com/openeew/openeew)
- [Open dataset](https://registry.opendata.aws/grillo-openeew/)

Use for:

- low-cost accelerometer hardware and firmware;
- deployment, provisioning, and edge/cloud lessons;
- public research data.

Use as a device/data reference, not an authoritative EEW scientific core.

### 11.2 Raspberry Shake and phone/community sources

Evaluate only feeds that are explicitly available for the intended real-time and redistribution use. Model timing, calibration, placement, connectivity, and correlated failure by device class. Community observations should begin as corroboration/shadow inputs, not sole alert triggers.

## 12. Desktop and visualization references

### 12.1 EEWD

- [Repository](https://github.com/SED-EEW/EEWD)
- [Project description](https://www.seismo.ethz.ch/en/home/bssed-imagewithtext/Earthquake-Early-Warning-Display-EEWD-Earthquake-early-warning-display-EEWD/)

Use for:

- QuakeML-RT client behavior;
- rapid maps and local ground-motion calculations;
- site effects, replay, and scenarios;
- EEW-specific UI patterns.

### 12.2 USGS Swarm

- [Repository](https://github.com/usgs/swarm)

Use for:

- waveform and spectrogram displays;
- station navigation;
- SeedLink/FDSN/Earthworm connectivity;
- monitoring UI patterns.

Swarm is a waveform-analysis client, not an EEW source system.

### 12.3 EEWDisplay / UserDisplay operations material

Use publicly available ShakeAlert EEWDisplay operations documentation as a product and message-semantics reference. Production ShakeAlert feeds and credentials remain controlled; do not embed or redistribute unauthorized access.

## 13. Distributed Acoustic Sensing and fiber sensing

### 13.1 FDSN DAS metadata draft

- [FDSN DAS metadata documentation](https://docs.fdsn.org/projects/das-metadata/en/draft/)

Use for a candidate interoperable description of cable, fiber, interrogator, acquisition, channel groups, and channels. It is a draft: pin the schema version and preserve an internal compatibility layer rather than treating it as frozen.

### 13.2 SeisBench DAS support

- [SeisBench repository](https://github.com/seisbench/seisbench)

Use for:

- DAS dataset/model interfaces;
- DeepSubDAS examples;
- edge-feature research.

### 13.3 Submarine/fiber EEW studies

Study primary papers and operational demonstrations for:

- DAS earthquake detection and phase picking;
- telecom-fiber coexistence;
- repeater/range limitations;
- clipping/cycle-skipping during strong motion;
- directional sensitivity and coupling;
- edge processing and data reduction.

The project should model DAS as a correlated line sensor. Adjacent channels are not independent votes.

### 13.4 Project DAS input contract

Prefer edge products:

- coherent phase picks and uncertainty;
- channel-group and cable-segment quality;
- amplitude/strain-rate envelopes;
- wavefront slope/direction features;
- selected waveform snippets;
- cable geometry, gauge length, channel spacing, orientation, and coupling metadata;
- interrogator processing and transport timestamps.

Raw DAS retention and transfer require a separate capacity and provider agreement.

## 14. Reference review checklist

Before relying on a reference:

- pin a version/commit or DOI;
- verify current project status;
- read the license and dependency licenses;
- verify model-weight and dataset terms separately;
- identify patents or field-of-use restrictions;
- determine whether the algorithm is causal and evaluated on continuous streams;
- identify the region, instruments, and magnitude range;
- distinguish catalog performance from EEW performance;
- reproduce a minimal reference result;
- record known failure modes and how the project will test them.

<!-- END docs/04-technical-references.md -->

---

<!-- BEGIN docs/05-licensing-and-governance.md -->

# Licensing, Governance, Release Stages, and Claim Control

_Last technical review: 2026-08-12._

This document is an engineering governance plan, not legal advice. Obtain qualified legal review before distributing a public alert service, integrating ambiguous dependencies, or implementing patented/possibly patented methods.

## 1. Choose a licensing strategy explicitly

There are two coherent strategies. Mixing them informally creates avoidable legal and architectural risk.

### Strategy A — permissive clean-room core

Default license: **Apache-2.0**, subject to legal review.

Use when the priority is:

- a broadly reusable protocol/server/client core;
- commercial and research adoption;
- explicit contributor patent grant;
- clean-room implementation of scientific methods from standards and papers;
- optional process/API interoperability with copyleft systems.

Requirements:

- no copied GPL/AGPL implementation code in the Apache core;
- dependency and generated-code review;
- clean-room records for methods derived from incompatible implementations;
- a documented policy for optional copyleft adapters and sidecars;
- patent/FTO review for material scientific methods.

### Strategy B — integrated copyleft platform

Possible license: AGPL/GPL-compatible, selected by counsel and dependency analysis.

Use when the priority is:

- deep reuse of SeisComP/SED-EEW or another copyleft stack;
- faster integration with mature operational seismology components;
- willingness to distribute corresponding source under the applicable terms.

Requirements:

- deliberate acceptance of network-copyleft obligations where applicable;
- contributor and deployment policy consistent with the selected license;
- clear boundaries for separately licensed models/data;
- no claim that a permissive subdirectory neutralizes an integrated derivative work.

### Decision rule

Record the strategy in an ADR before substantive implementation. Reconsidering it later may require a clean reimplementation or license change that not all contributors can approve.

## 2. License and rights boundaries

Examples requiring version-specific review:

- historical GlobalQuake code: permissive historical source, but post-1.0 behavior is not open source;
- OpenEEW: permissive code/data components with separate data terms to verify;
- SeisComP and SED-EEW components: copyleft-family obligations vary by component/version;
- EEWD, PRESTo, TEAM, OpenQuake, NonLinLoc, and research repositories: verify exact license and dependencies;
- model architectures, pretrained weights, tokenizers/preprocessors, and calibration files: may have different terms;
- waveform data, StationXML, catalogs, GNSS, site models, Vs30, population data, and basemaps: provider-specific terms;
- papers and standards: permission to read/implement is not permission to copy figures, text, or code;
- scientific methods: may be covered by patents or licensed implementations even when described publicly.

Do not assume:

- a public GitHub repository permits unrestricted reuse;
- the license badge covers submodules, vendored code, model weights, or data;
- a paper grants a patent license;
- process separation automatically resolves GPL/AGPL obligations;
- an HTTP API is a legal safe harbor;
- public station data may be redistributed indefinitely;
- archived data terms authorize real-time capture or public relay;
- a model code license applies to its weights or training corpus.

## 3. Machine-readable provenance inventory

Every dependency, model, coefficient package, dataset, provider, and generated artifact must have a record containing at least:

```yaml
id: stable-project-id
name: human-readable name
kind: code | model | weights | dataset | provider | coefficient | standard | generated
version: exact release, commit, DOI, or data snapshot
source: canonical URL or provider identifier
retrieved_at: UTC timestamp
license_expression: SPDX expression or UNKNOWN
license_files: retained paths/hashes
copyright_holders: []
patent_or_fto_notes: ""
model_weight_terms: ""
data_terms: ""
redistribution_allowed: yes | no | conditional | unknown
attribution_required: ""
citation: ""
integration_mode: copied | linked | ffi | subprocess | api | reimplemented | reference-only
clean_room_record: path-or-null
region_and_instruments: ""
generated_method: ""
reviewer: ""
review_date: ""
known_limitations: []
```

Unknown is a blocking state for distribution, not an invitation to guess.

## 4. Clean-room implementation protocol

Use when a scientific method is described publicly but an available implementation is incompatible, unavailable, or legally uncertain.

1. Create a requirements document derived from standards, papers, equations, and public behavior—not source code.
2. Record every source and quotation boundary.
3. Keep incompatible source out of the implementation workspace where practical.
4. Have an implementer work from the clean requirements and independent tests.
5. Use independently generated fixtures and publicly documented formulas.
6. Have a separate reviewer compare behavior, provenance, and potential copying.
7. Retain the design log, test generation, and review record.
8. Complete patent/FTO review before public or commercial deployment where the method is material.

A clean-room process reduces copyright risk; it does not resolve patent risk.

## 5. Compliance automation

Adopt from the first release:

- SPDX identifiers in manifests and source headers where appropriate;
- REUSE-compatible license/copyright files or an equivalent auditable scheme;
- dependency license scanning with a reviewed allow/deny/exception list;
- SBOM generation in SPDX or CycloneDX format;
- model cards and dataset/provider datasheets;
- signed release artifacts and provenance attestations;
- pinned dependencies and reproducible or independently verifiable builds;
- secret scanning and credential rotation;
- release manifest containing code, model, coefficient, schema, and configuration hashes;
- retained notices and attribution bundle.

Automated scanning is evidence, not a legal conclusion.

## 6. Governance roles

At minimum define:

- **Maintainers:** code integration and release operation.
- **Scientific reviewers:** metric, model, coefficient, and regional-package approval.
- **Data/provenance owner:** provider terms, inventories, retention, and labels.
- **Security owner:** threat model, keys, incident response, and supply chain.
- **Operations owner:** live capture, shadow service, availability, and rollback.
- **Human-factors/accessibility reviewer:** alert wording, modality, and UI tests.
- **Independent reviewers:** external scientific and security review before public-candidate claims.

One person may fill several roles during research, but approvals and conflicts must be explicit.

## 7. Change control

### 7.1 Scientific changes

A change to picker, association, source, magnitude, ground motion, site model, fusion, or policy requires:

- model/coefficient/configuration version;
- registered before/after replay;
- all primary and protected slices;
- uncertainty/calibration results;
- data leakage review;
- rollback artifact;
- prospective candidate lineage when promoted to shadow.

### 7.2 Policy changes

Alert-policy changes require:

- a declared cost class and affected users/actions;
- utility, precision/recall, calibration, lead-time, and churn comparisons;
- two-person approval in continuous shadow and later stages;
- no in-place post-event tuning of a frozen candidate.

### 7.3 Schema and protocol changes

Require:

- compatibility statement;
- old-reader/new-writer and new-reader/old-writer tests where supported;
- migration and expiry behavior;
- signed test vectors;
- replay of previous alerts and cancellations.

## 8. Release stages

### R0 — Offline research

Allowed:

- historical and synthetic replay;
- algorithm experiments;
- unstable internal schemas;
- no public real-time alerts.

Required labeling:

- experimental research;
- not for safety decisions;
- results depend on stated evidence class.

### R1 — Live capture and internal shadow

Allowed:

- legally permitted real-time capture;
- live internal processing;
- operator/reference-client test alerts;
- frozen candidate lineages.

Required:

- complete canonical ledger and capture integrity;
- no general public call to action;
- monthly scorecards and incident records;
- explicit upstream versus internal downtime;
- no retroactive reinterpretation of frozen outputs.

### R2 — Closed pilot

Allowed:

- invited, trained participants;
- test notifications clearly distinguished from official alerts;
- limited operational integrations that cannot create hazardous action.

Required:

- participant consent and privacy controls;
- support/incident channel;
- signed messages, cancellation/expiry, health visibility;
- prospective scorecards and independent review plan;
- official alerts remain primary where available.

### R3 — Public experimental candidate

Prerequisites:

- relevant C-class gates in `docs/02`;
- governance-approved rare-event rate limits and confidence bounds;
- minimum prospective exposure;
- independent scientific, security, operations, and accessibility review;
- stable signed protocol, failover, incident response, and public limitations;
- legal review of claims, data rights, patents/FTO, and operator responsibility.

Public availability is not equivalent to life-safety qualification.

### R4 — Public experimental service

Possible only after R3 approval.

Required:

- conspicuous experimental/source labeling;
- no official-authority implication;
- official native alerts recommended as primary where available;
- current system health and data age;
- public performance/incident reports;
- configurable alert profiles with conservative defaults;
- rapid rollback and key-revocation capability.

### R5 — Automated protective action

A separate engineering and legal program, not a normal client feature.

Require:

- site-specific hazard and equipment analysis;
- redundant independent alert paths;
- deterministic local controller and fail-safe state;
- bounded actuation cost and recovery;
- formal commissioning with the controlled system;
- operator ownership and liability allocation;
- no dependency on the consumer UI;
- much stronger false-actuation and missed-actuation evidence than human notification.

## 9. Prospective evaluation governance

Use frozen candidate **lineages**, not one permanently frozen system.

- Freeze version, models, coefficients, policy, and evaluation before exposure begins.
- Run successors side by side; never rewrite the evaluated candidate.
- Attribute exposure and outcomes to the exact lineage.
- Record all emitted, suppressed, cancelled, expired, and failed decisions.
- Publish negative cases and downtime.
- Prevent maintainers from repeatedly peeking at the final holdout without creating a new evaluation lineage.
- Separate prospective evidence from retrospective explanation.

## 10. Threat model baseline

### 10.1 Upstream integrity

Risks:

- spoofed or compromised provider;
- malformed payloads;
- replayed old waveform data;
- wrong metadata or station coordinates;
- correlated provider failure.

Controls:

- transport provenance and session identity;
- parser sandboxing/fuzzing;
- time and sequence consistency;
- provider-specific trust/health scores;
- physical arrival-pattern consistency;
- corroboration across genuinely independent providers where available;
- no rule that assumes “multi-provider” when all streams share one upstream path.

Public SeedLink is not uniformly authenticated end to end; assess each provider and transport rather than stating one universal property.

### 10.2 Distribution integrity

Require:

- signed products/alerts;
- key IDs, rotation, revocation, and compromise playbook;
- expiry and anti-replay;
- idempotent revisions;
- client trust-store update path;
- offline/stale state that fails visibly.

### 10.3 Denial of service and overload

Require:

- bounded queues and memory;
- input rate limits without suppressing trusted active-event evidence;
- priority shedding;
- provider isolation;
- capture/science/gateway failure containment;
- explicit stale and degraded states.

### 10.4 Supply chain

Treat model weights, coefficients, data snapshots, and build scripts as code-equivalent artifacts. Require hashes, signatures/provenance, review, and rollback.

### 10.5 Configuration and insider risk

Require signed deployment bundles, audit trail, least privilege, and two-person approval for public policy, signing, and model/configuration promotion.

### 10.6 Client and local automation

Clients reject unsigned, expired, replayed, semantically unsupported, or clock-invalid messages. Local automation is authenticated, rate-limited, logged, and disabled by default.

## 11. Privacy and human factors

### 11.1 Location privacy

The server should not require continuous precise user location merely to deliver an area feed. Prefer:

- broad regional subscriptions;
- local site-policy calculation on the client;
- coarse or hashed telemetry where analytics are needed;
- opt-in diagnostics with retention limits;
- no sale or unrelated reuse of alert/location data.

### 11.2 Community sensors

Low-cost or phone-based contributors require:

- consent and deletion policy;
- location and device-identity minimization;
- abuse/spoof resistance;
- class-level reliability rather than public exposure of a household;
- explicit data and redistribution terms.

### 11.3 Alert design

Test:

- comprehension under time pressure;
- differentiation from official warnings and routine notifications;
- hearing, vision, motor, cognitive, and language accessibility;
- alarm fatigue and repeated revisions;
- cancellation and “shaking may already have begun” wording;
- countdown uncertainty;
- behavior when no advance warning is possible.

## 12. Unsupported claims until evidence and review permit them

Do not state:

- “life-safety grade”;
- “certified” or “qualified” without naming the authority and scope;
- “equivalent to ShakeAlert/JMA” based on selected events or component latency;
- “predicts earthquakes” when it detects a rupture already in progress;
- “zero false alerts” from finite exposure;
- “global accuracy” from one region;
- “X ms latency” while excluding provider packetization, transport, association, policy, or delivery;
- “independent sensors” for correlated DAS channels or colocated streams;
- “deterministic” without specifying platform, canonical trace, and tolerance policy;
- “open data” when the provider permits access but not redistribution;
- “more accurate” without a registered paired benchmark and uncertainty.

## 13. User-facing minimums for live stages

Display or expose:

- source: official, partner, project experimental, or local simulation;
- data age and connection state;
- event/product revision and lifecycle;
- uncertainty and track disagreement;
- predicted versus observed shaking;
- alert action, threshold, probability, and expiry;
- cancellation/downgrade state;
- degraded mode and missing scientific tracks;
- near-source/no-warning limitation;
- link or identifier for the public incident/performance record after the event.

A countdown is an estimate with uncertainty, not a stopwatch to guaranteed shaking.

## 14. Incident response

Define severity classes for:

- false event declaration;
- missed consequential event;
- materially wrong location/magnitude/ground-motion product;
- late or failed distribution;
- signing-key or supply-chain compromise;
- provider/capture data loss;
- privacy breach;
- unsafe automation behavior.

For each class define:

- detection and paging;
- immediate containment;
- alert cancellation or key revocation;
- evidence preservation;
- public/internal communication;
- rollback;
- post-incident report and action tracking;
- whether prospective exposure for the candidate remains valid.

## 15. Project framing

The target is not a prettier earthquake monitor. It is a reproducible scientific and operational platform whose claims can be independently tested against:

- causal detection and pick performance;
- event association;
- source and magnitude trajectories;
- predicted and observed ground motion;
- site warning opportunity and actual lead time;
- false, missed, duplicate, and cancelled alerts;
- distribution and client latency;
- availability, recovery, and security;
- deterministic replay;
- prospective generalization;
- legal, provenance, privacy, and governance constraints.

<!-- END docs/05-licensing-and-governance.md -->

---

<!-- BEGIN docs/06-risks-and-open-questions.md -->

# Risks and Open Questions

_Last review: 2026-08-12._

A project of this scope is more likely to fail through hidden assumptions, unmeasurable claims, or unsustainable operations than through raw algorithmic difficulty. Review this register at every iteration boundary. Each risk should have an owner, current status, next evidence, and retirement criterion in the project tracker.

## 1. Risk summary

| ID | Risk | Impact | Earliest retirement work |
|---|---|---|---|
| R1 | Public real-time data cannot support the intended regional products | Critical | Iteration 0 provider/station/latency/terms audit |
| R2 | Provider packetization and latency dominate software improvements | High | Capture spike and captured-latency decomposition |
| R3 | Reference catalogs, picks, depths, and magnitudes are uncertain or inconsistent | High | Versioned label and matching protocol |
| R4 | Rare-event gates cannot be verified in a practical period | High | Gate classes, confidence bounds, candidate lineages |
| R5 | Deterministic replay is defined unrealistically | High | Canonical-ledger determinism tests in Iteration 1 |
| R6 | Raw capture and corpus storage become financially unsustainable | High | Tiered retention and measured byte-rate budget |
| R7 | Licensing, provider terms, weights, data, or patents block distribution | Critical | Strategy ADR and provenance/FTO inventory |
| R8 | Scope and architecture complexity prevent a usable vertical slice | High | Modular monolith and VS-1/VS-2 gates |
| R9 | Learned models overfit a region, network, or label pipeline | High | temporal/network/instrument holdouts |
| R10 | Strong-motion clipping or absence breaks large-event and direct-motion goals | High | station audit, dynamic-range tests, GNSS/finite-source alternatives |
| R11 | Simultaneous events and large ruptures defeat event identity | High | multi-hypothesis and finite-rupture suites |
| R12 | Upstream or supply-chain compromise creates false evidence | Critical | threat model, provenance, fuzzing, signing, corroboration |
| R13 | Human-factors design causes alarm fatigue or harmful action | Critical | staged pilots and registered usability/accessibility tests |
| R14 | Client location and community-sensor data create privacy risk | High | local policy calculation and minimization design |
| R15 | Time synchronization errors invalidate latency claims or event solutions | High | clock-quality instrumentation and fault injection |
| R16 | Provider endpoints, protocols, and terms change during evaluation | High | provider monitoring and reproducible endpoint inventory |
| R17 | Funding, staffing, or bus factor cannot sustain 24/7 shadow operation | High | operations/funding ADR and runbook ownership |
| R18 | Legal/operator liability exceeds an open-source research project’s capacity | Critical | staged claims, counsel, operator model, no implicit safety promise |

## 2. Detailed risks

### R1 — Public real-time data may be scientifically insufficient

**Assumption at risk:** a publicly accessible stream in the preferred region contains enough timely broadband, strong-motion, and possibly GNSS evidence to meet the desired source and site-shaking goals.

Possible failures:

- operational stations are not exposed publicly in real time;
- only vertical or broadband channels are available;
- strong-motion streams are delayed, restricted, or absent;
- public endpoints have materially different telemetry from official internal paths;
- metadata or instrument response is incomplete;
- provider terms prohibit the needed retention or redistribution.

**Impact:** critical. Code quality cannot recover evidence that never arrives.

**Retirement evidence:** Iteration 0 measured census and latency sample for at least two candidate regions. The region ADR states which scientific tracks are supported, degraded, or excluded.

**Do not pre-commit:** statements that New Zealand, Chile, California, or another region is “more open” without a current provider audit.

### R2 — Upstream latency and packetization dominate

A picker that runs in 20 ms cannot compensate for multi-second recordization or provider transport delay.

**Impact:** high. The project may optimize the wrong boundary and advertise misleading model latency.

**Retirement evidence:** raw-capture timestamps, packet size/record duration, stream data age, and full latency decomposition. Compare code changes on captured-latency replay.

**Mitigation:** prioritize providers/streams by measured data age; preserve direct observed-motion paths; make upstream limitations visible.

### R3 — Reference data have a quality ceiling

Reviewed catalogs can change, depth may remain poorly constrained, magnitude scales differ, phase labels conflict, and post-event ground-motion processing can vary.

**Impact:** high. Apparent model error or improvement may be label artifact.

**Retirement evidence:** versioned reference records, scale-preserving magnitude policy, label strata, adjudication, processing hashes, and sensitivity to alternate credible references.

**Mitigation:** report reference uncertainty; do not call a single catalog “truth”; avoid aggregate metrics that silently mix Mw, ML, and Md.

### R4 — Rare-event claims are underpowered

Great earthquakes and catastrophic false public declarations are rare. A percentage such as “<5% large-event underestimation” cannot be established from a handful of events.

**Impact:** high. Gates become decorative or encourage overclaiming.

**Retirement evidence:** gate classes, sentinel treatment, exact event counts, exposure-based upper bounds, synthetic labeling, and candidate-lineage prospective evaluation.

**Mitigation:** publish uncertainty and insufficient-evidence verdicts. Never convert zero observed events into zero rate.

### R5 — Determinism is defined too broadly

Bitwise identity of all logs across hardware, GPU kernels, thread schedules, and wall-clock timestamps is unrealistic.

**Impact:** high. The project may abandon its central replay guarantee after repeated false failures.

**Retirement evidence:** canonical decision-ledger scope, pinned-platform D1 tests, cross-platform D2 tolerances, deterministic reference inference, and decision-boundary analysis.

**Mitigation:** exclude incidental logs from canonical determinism while retaining every semantically relevant observation and decision.

### R6 — Storage and data stewardship are unsustainable

At the stress profile, raw 32-bit sample values alone are approximately 189 TB/year before protocol overhead, indexes, derived products, redundancy, or backups. DAS can exceed this by orders of magnitude.

**Impact:** high. Unfunded retention promises lead to silent deletion or capture failure.

**Retirement evidence:** measured compression/byte rates, hot/warm/cold tiers, event/noise/failure sampling, provider-compliant retention, integrity audits, and funded budget.

**Mitigation:** keep content-addressed manifests; preserve high-value intervals; down-tier rather than rewrite; make missing capture explicit.

### R7 — Rights and patent/FTO problems appear late

Risks include copyleft dependencies, model-weight restrictions, training-data terms, provider redistribution limits, map/population licensing, and patented scientific methods.

**Impact:** critical. A technically complete system may be legally undistributable.

**Retirement evidence:** strategy ADR, machine-readable inventory, legal review, clean-room records, patent/FTO notes, SBOM, and release notice bundle.

**Mitigation:** treat unknown terms as blocking; do not assume process separation or public access resolves obligations.

### R8 — The project becomes an architecture program instead of an EEW system

A broker, microservices, multiple learned models, distributed storage, mobile clients, DAS, and global coverage can consume years before one honest end-to-end scorecard exists.

**Impact:** high.

**Retirement evidence:** modular-monolith ADR, bounded iteration milestones, VS-1 and VS-2, workload-driven service splits, and one selected region.

**Mitigation:** one simple baseline per stage; one learned challenger only when it addresses a measured deficiency; no decorative UI before actionable-path evidence.

### R9 — Regional and dataset overfitting

Learned pickers, station corrections, magnitude relations, site terms, and policy thresholds can memorize one network or label process.

**Impact:** high. Retrospective performance fails prospectively or in another region.

**Retirement evidence:** chronological, network, instrument-family, and region holdouts; event-family grouping; model-overlap checks; prospective candidate results.

**Mitigation:** preserve simple physical baselines and per-region calibration; label global fallback lower confidence.

### R10 — Strong-motion evidence clips or is absent

The direct observed-motion and finite-source paths need adequate dynamic range and timely coverage. Broadband channels may clip; low-cost accelerometers may be noisy; public strong-motion feeds may be sparse.

**Impact:** high, especially for M7+ events.

**Retirement evidence:** channel audit, clipping/saturation detection, recorded large-event/synthetic dynamic-range tests, and GNSS/finite-source fallback performance.

**Mitigation:** combine sensor classes; expose saturation; never infer small shaking from a clipped or missing signal.

### R11 — Event identity fails during concurrent or extended ruptures

A large rupture can look like multiple events, while simultaneous earthquakes can be merged. Alert updates may attach to the wrong identity.

**Impact:** high. Duplicate, cancelled, or misdirected alerts.

**Retirement evidence:** registered pair/triple matrix, finite-rupture simulations, split/merge lineage tests, and prospective sequence scorecards.

**Mitigation:** immutable hypothesis lineage, competing hypotheses, source-track independence, and idempotent client revisions.

### R12 — Malicious or corrupted evidence enters the pipeline

Possible vectors:

- compromised/spoofed provider;
- replayed old waveform data;
- malformed parser input;
- poisoned model or coefficient bundle;
- signing-key compromise;
- configuration/insider error.

**Impact:** critical.

**Retirement evidence:** fuzzing, provenance/signatures, physical-consistency tests, trust and provider independence analysis, key-rotation/revocation drills, signed deployment bundles, and red-team faults.

**Mitigation:** bounded parsers/queues, least privilege, multi-source corroboration where truly independent, and visible degraded state.

### R13 — Human factors create harm despite scientific accuracy

Too many revisions, alarming sounds, unclear probability, mistaken authority, or exact-looking countdowns may cause poor behavior.

**Impact:** critical for public stages.

**Retirement evidence:** trained closed pilot, comprehension and accessibility tests, alarm-fatigue measurement, cancellation testing, and independent human-factors review.

**Mitigation:** separate event facts from recommended action; distinguish official and experimental sources; conservative defaults; no automation through consumer UI.

### R14 — Location and community-sensor privacy

A centralized system could accumulate precise user locations, household sensor locations, device IDs, and behavioral telemetry.

**Impact:** high and potentially regulatory.

**Retirement evidence:** privacy threat model, local site-policy calculation, data minimization, consent/deletion process, retention limits, and security review.

**Mitigation:** regional feeds, local filtering, opt-in diagnostics, and pseudonymous/class-level sensor products.

### R15 — Clock error invalidates latency and science

NTP failure, station clock drift, server offset, client sleep, and provider timestamp errors can appear as low/high latency or wrong source geometry.

**Impact:** high.

**Retirement evidence:** clock quality in every boundary record, monotonic-duration use, injected clock faults, and excluded/degraded rules.

**Mitigation:** PTP where justified, monitored NTP, holdover alarms, reference-client instrumentation, and no RTT/2 one-way claims.

### R16 — Providers and protocols change

Endpoints migrate, resume state becomes invalid, StationXML epochs change, protocol support evolves, or service policies are revised.

**Impact:** high for long prospective runs.

**Retirement evidence:** living provider inventory, announcement subscriptions, compatibility tests, endpoint migration drills, and immutable capture manifests.

**Mitigation:** adapter tests, version negotiation, duplicate-safe reconnect, and explicit exposure gaps.

### R17 — Operations and bus factor are unsustainable

A credible shadow service requires on-call response, storage, monitoring, labels, releases, security updates, and incident reports.

**Impact:** high. An unattended research server can become silently stale while appearing active.

**Retirement evidence:** named ownership, runbooks, funding/capacity plan, rotation, recovery drills, and succession/governance policy.

**Mitigation:** narrow initial scope, managed infrastructure where justified, automation, and honest availability claims.

### R18 — Liability and operator responsibility are unresolved

Open-source publication does not define who operates the feed, controls signing keys, responds to incidents, or bears responsibility for alerts and automation.

**Impact:** critical for public stages.

**Retirement evidence:** legal review, operator entity/role, terms and limitations, incident responsibility, insurance/risk decision, and separate automation contracts.

**Mitigation:** remain at research/shadow stages until responsibility is explicit; do not imply that users should substitute the system for official alerts.

## 3. Open decisions requiring ADRs

### OQ1 — Who is the initial user?

Choose among:

- project researchers/operators;
- trained invited testers;
- public earthquake enthusiasts;
- facilities/automation integrators;
- regional network partners.

The correct policy, reliability, privacy, and UI requirements differ.

### OQ2 — Which first region?

Decide only after the current real-time data/provider audit. Record why rejected regions fail the initial objective.

### OQ3 — Which licensing strategy?

Apache clean-room core or copyleft-integrated platform. Include patent/FTO and contributor implications.

### OQ4 — What is the first deployable vertical slice?

Specify exact station count, provider set, source/magnitude range, site products, and unsupported tracks.

### OQ5 — What is the reference magnitude scale?

Define per region and per event class; preserve original scales and conversion uncertainty.

### OQ6 — What false-alert rate is acceptable for each action class?

Human advisory, audible urgent alert, institutional action, and automated protective control require different rate and confidence-bound limits.

### OQ7 — How much raw capture is retained?

Choose hot/warm/cold durations, event/noise sampling, replication, deletion, and provider-compliant redistribution.

### OQ8 — Which standards libraries enter the Rust core?

Evaluate `libslink`, `libmseed`, native Rust options, FFI safety, conformance, fuzzing, maintenance, and portability.

### OQ9 — What client transports are required initially?

Start with the simplest measured transport. QUIC, broker fan-out, CAP, MQTT, and webhooks are optional until a concrete consumer requires them.

### OQ10 — Is direct observed motion supportable in the first region?

Answer from public strong-motion coverage and latency, not from the existence of strong-motion stations in an official network.

### OQ11 — Is real-time GNSS supportable?

Define data access, latency, geometry, quality, and large-event benefit before building the track.

### OQ12 — What constitutes independent corroboration?

Two endpoints may share one upstream acquisition path. Define provider, network, station, and infrastructure independence.

### OQ13 — Who owns live signing keys and incident response?

This must be answered before any external pilot feed.

### OQ14 — How will the project be funded and staffed during prospective evaluation?

Prospective evidence can require years. Define sustainable operations before promising a multi-year gate.

## 4. Risk-review template

For each iteration boundary, update:

```yaml
risk_id: R1
status: open | mitigating | retired | accepted
owner: person-or-role
last_reviewed: UTC date
current_evidence: []
next_test_or_decision: ""
retirement_criterion: ""
residual_risk: ""
impact_on_current_iteration: ""
```

A risk is not retired because a document mentions it. It is retired only by the specified evidence or an explicit accepted-risk decision.

<!-- END docs/06-risks-and-open-questions.md -->

---

<!-- BEGIN docs/07-experimental-ideas.md -->

# Experimental and Novel Ideas

_Last review: 2026-08-12._

These are bounded challengers, not commitments. No experiment enters the authoritative path because it is novel, fashionable, or performs well on one event set.

Every experiment record must define before execution:

```text
hypothesis
baseline
eligible data and protected holdout
causal information available at each output time
primary and secondary metrics
resource and latency budget
calibration test
failure and domain-shift slices
promote, continue, and kill criteria
license/model/data/patent provenance
production integration cost
```

Experiments run offline or in shadow. Promotion still requires the normal engineering, replay, scientific, provenance, and prospective gates.

## Tier 1 — high-value experiments after the baseline stage exists

### E1 — Streaming state-space phase picker

**Extends:** Iteration 4.

**Hypothesis:** a compact causal state-space or recurrent model with persistent per-station state can reduce arrival-to-pick delay and inference cost relative to sliding-window CNN/transformer pickers without increasing continuous false picks.

**Baseline:** calibrated classical picker and selected windowed learned picker.

**Experiment:** train/evaluate on continuous streams; include state reset, packet gaps, sample-rate changes, reconnects, and long quiet intervals. Measure per-sample compute, end-to-end pick delay, error, calibration, false picks/station-hour, and memory per station.

**Promote when:** it improves the registered latency/accuracy frontier on the locked temporal/network holdout and has deterministic state serialization/replay.

**Kill when:** gains disappear after queue/preprocessing cost, or hidden-state corruption causes unstable behavior after gaps/reconnects.

### E2 — Regional self-supervised waveform pretraining

**Extends:** Iteration 4 and later feature models.

**Hypothesis:** self-supervised pretraining on the project’s legally usable continuous noise and event archive improves low-SNR and unseen-station phase picking with fewer manual labels.

**Experiment:** compare identical downstream architectures initialized randomly, from public pretrained weights, and from regional self-supervision. Keep event families and stations separated across protected splits.

**Promote when:** unseen-network/instrument performance improves without worse calibration or false-pick burden.

**Kill when:** apparent benefit vanishes after leakage controls or requires data rights incompatible with distribution.

### E3 — Three-component polarization as an independent constraint

**Extends:** Iterations 4–6.

**Hypothesis:** causal polarization/azimuth features from the first P arrival can reject single-station noise and shrink early location posteriors.

**Experiment:** produce an uncertainty-aware azimuth or polarization-quality observation; fuse it as a weak likelihood term rather than a hard bearing. Test orientation errors, site scattering, missing components, boreholes, and low SNR.

**Promote when:** early location posterior area or false-hypothesis rate improves on independent events without introducing directional bias.

**Kill when:** site/instrument effects dominate the signal or orientation metadata are too unreliable.

### E4 — Wavefield assimilation for direct observed motion

**Extends:** Iteration 8.

**Hypothesis:** assimilating live strong-motion envelopes into a simple propagating wavefield/nowcast can improve near-term local threshold forecasts over nearest-station or isotropic PLUM-like propagation.

**Important limitation:** this path avoids reliance on source magnitude and therefore avoids **source-estimator** magnitude saturation. It can still fail through sensor clipping, sparse geometry, telemetry delay/loss, path/directivity effects, and poor site representation.

**Experiment:** compare nearest-neighbor propagation, isotropic radius growth, advection/diffusion-like assimilation, and a source-based forecast. Score threshold precision/recall, calibration, spatial over-warning, latency, and behavior with station loss.

**Promote when:** warning utility improves at equal or lower missed-threshold rate and compute remains bounded.

**Kill when:** model complexity adds latency without robust out-of-event improvement.

### E5 — Conformal calibration guard layer

**Extends:** Iterations 6–10.

**Hypothesis:** split or online conformal methods can provide useful empirical coverage diagnostics and adaptive interval inflation under modest distribution shift.

**Constraint:** formal conformal coverage depends on exchangeability or related assumptions that may fail during regional, seasonal, network, or event-size drift. Do not advertise distribution-free guarantees under arbitrary live drift.

**Experiment:** apply conformal correction to magnitude, location radius, and site-exceedance outputs; test chronological, network, instrument, seasonal, and large-event shift. Monitor interval width and conditional coverage.

**Promote when:** calibration improves with acceptable sharpness and the method enters a visible degraded state when assumptions fail.

**Kill when:** valid coverage requires intervals too broad to be useful or online adaptation masks abrupt model failure.

### E6 — Deterministic distributed-system simulation

**Extends:** Iterations 1, 11–13.

**Hypothesis:** a deterministic simulator of providers, clocks, queues, gateways, clients, keys, and failures finds state-machine and latency bugs that waveform replay alone misses.

**Experiment:** model packetization, asymmetric network delay, reconnect/resume, host pause, disk pressure, key rotation, gateway failover, client sleep, and concurrent alert revisions. Use property-based generation plus retained minimal counterexamples.

**Promote when:** seeded faults are detected, failures reproduce exactly, and the simulator prevents regressions in canonical decisions/client state.

**Kill:** no general kill criterion; constrain scope if maintenance exceeds the defects found.

### E7 — Metamorphic and differential scientific testing

**Extends:** all scientific stages.

**Hypothesis:** invariants and cross-implementation comparisons expose scientific bugs that labeled event sets miss.

Valid candidate relations include:

- time-shifting every sample/pick shifts origin and outputs by the same amount;
- reordering transport packets within the allowed jitter window leaves the canonical result unchanged;
- duplicating an identical packet does not change evidence weight;
- unit-preserving representation changes produce equivalent physical features;
- removing an unused observation does not change a decision;
- rotating horizontal components and metadata consistently preserves rotation-invariant products;
- reference travel-time tables agree within registered tolerance.

**Do not use as a universal invariant:** monotonic decrease of predicted shaking with distance. Real source directivity, basin, path, and site effects can violate it. Restrict monotonic checks to a deliberately homogeneous point-source/reference-rock baseline.

**Promote when:** mutation testing shows the relation suite catches realistic seeded scientific defects.

## Tier 2 — research tracks after Vertical Slice 1

### E8 — Amortized neural posterior for source parameters

**Extends:** Iterations 6–7.

**Hypothesis:** simulation-based inference can emit a calibrated source posterior faster than search-based location during the sparse first seconds.

**Experiment:** train on regional simulations whose noise, station availability, timing, and transport models are fitted to capture data. Validate simulation-based calibration, then real-event coverage and error against the physical locator.

**Promote when:** real-event calibration and early error improve, and the model remains independently inspectable as a challenger.

**Kill when:** synthetic calibration does not transfer, posterior modes collapse incorrectly, or the training simulator omits important real failure modes.

### E9 — Learned 3-D travel-time emulator

**Extends:** Iteration 6.

**Hypothesis:** a neural eikonal/travel-time emulator can make regional 3-D travel times fast enough for first-alert location and reduce later solution jumps.

**Experiment:** train against a validated eikonal solver; map maximum/P99 and spatially structured travel-time error; replay events using identical association and likelihood.

**Promote when:** emulator error is below the effective pick/model error floor across the protected volume and location/revision metrics improve.

**Kill when:** errors concentrate near the surface, network edge, or other high-value source regions.

### E10 — Graph-neural association challenger

**Extends:** Iteration 5.

**Hypothesis:** a dynamic station/pick graph improves association during dense overlapping sequences.

**Experiment:** train on historical sequences plus synthetic overlap; output calibrated assignment probabilities and candidate hypotheses into the same hypothesis manager used by the baseline.

**Promote when:** simultaneous-event and sequence performance improves at equal alert-eligible false-hypothesis rate and within the latency budget.

**Kill when:** assignments are uncalibrated/uninspectable, domain shift is severe, or bounded worst-case compute cannot be guaranteed.

### E11 — ETAS-conditioned sequence priors

**Extends:** Iterations 5 and 10.

**Hypothesis:** a real-time aftershock-rate prior can reduce duplicate hypotheses and alert churn during sequences.

**Experiment:** replay complete foreshock/mainshock/aftershock and swarm intervals with and without the prior. Score duplicates, merges, churn, and latency for large aftershocks/mainshocks.

**Promote when:** sequence burden falls without material delay or recall loss for alert-worthy events.

**Kill when:** elevated prior suppresses an independent event or delays an M≥5 target beyond the registered tolerance.

### E12 — Ambient-noise and residual-derived site features

**Extends:** Iteration 8.

**Hypothesis:** rolling station residuals and ambient-noise features can improve regional site adjustment beyond static Vs30 alone.

**Caution:** HVSR is not a direct, universal measurement of nonlinear earthquake amplification. Treat it as a candidate feature with frequency, amplitude, geology, and installation limitations.

**Experiment:** compare no-site, static Vs30, published regional site terms, residual-learned terms, and residual-plus-HVSR features on chronological/event holdouts. Separate station-specific memorization from transferable site class performance.

**Promote when:** instrumental PGA/PGV/SA and MMI metrics improve with stable calibration and no leakage.

**Kill when:** terms drift below the effect size, encode instrument changes rather than site response, or fail on held-out stations.

### E13 — Offline decision-theoretic policy search

**Extends:** Iteration 10.

**Hypothesis:** optimizing a transparent parametric policy against a registered cost-loss function yields a better warning frontier than hand-tuned thresholds.

**Constraint:** optimization is offline. The deployed policy is frozen, human-readable, versioned, and auditable. No online black-box reinforcement learning controls alerts.

**Experiment:** define costs for late/missed/false/duplicate/cancelled alerts by action class; optimize on development replay; evaluate once on protected holdout; bootstrap policy stability.

**Promote when:** holdout utility improves without violating calibration or rare false-event constraints.

**Kill when:** small corpus perturbations radically change the selected policy or the utility assumptions cannot be defended.

### E14 — Community and consumer sensors as corroboration

**Extends:** Iterations 10 and 15.

**Hypothesis:** legally accessible low-cost accelerometer, Raspberry Shake, OpenEEW, or phone-derived products can improve event confidence or posterior width when used as device-class-specific corroboration.

**Legal/data prerequisite:** do not assume MyShake-style or other consumer triggers are publicly ingestible. Confirm an authorized API/feed, retention rights, privacy terms, and redistribution rules before any live experiment.

**Experiment:** begin in shadow; model device class, placement, clock, calibration, connectivity, and correlated failure. Never let the class become a sole alert trigger during the experiment.

**Promote when:** alert-boundary precision/calibration improves with no material recall/latency regression and privacy/security review passes.

**Kill when:** feed access is unauthorized, timing is unusable, or class noise/trust cannot be stabilized.

## Tier 3 — long-horizon experiments after Vertical Slice 2

### E15 — Neural-operator regional ground-motion fields

**Extends:** Iterations 8–9.

**Hypothesis:** a neural operator trained on a sufficiently comprehensive regional 3-D simulation library can approximate basin/directivity-sensitive ground-motion fields faster than physics simulation and improve over a GMPE ensemble for large events.

**First step:** audit public simulation coverage and licenses. Perform out-of-source-domain detection and leave-fault/scenario-out tests before training a large model.

**Promote when:** protected real-event or high-fidelity simulation tests improve calibrated field metrics and the model can reject unsupported source space.

**Kill when:** the simulation library is too sparse, synthetic-to-real residuals are structured, or uncertainty is dominated by omitted physics.

### E16 — Telecom DAS and offshore fiber for earlier evidence

**Extends:** Iteration 15.

**Hypothesis:** favorably routed, sufficiently coupled fiber can move effective sensing offshore or closer to a fault, yielding **seconds to tens of seconds** of additional detection/warning opportunity in some geometries.

Do not assume minutes of advantage. The gain depends on hypocenter/cable distance, wave speed, packetization, edge processing, interrogator range, cable coupling, orientation, clipping/cycle skipping, and transport.

**First step:** simulate realistic correlated cable observations and full edge-to-policy latency for the selected region. Compare the oracle warning opportunity with and without the cable.

**Promote to hardware partnership when:** modeled gain is material for consequential scenarios and robust to plausible coupling/latency failures.

**Kill when:** the regional geometry, processing, or access makes end-to-end gain negligible.

### E17 — Multipath last-mile delivery

**Extends:** Iterations 11–13.

**Hypothesis:** a compact signed alert frame delivered over independent paths—ordinary internet, cellular data/broadcast partner, satellite, LoRa, radio-data side channel, or local mesh—improves receipt during the event-induced outage regime.

**Experiment:** define one canonical compact message and measure one alternative path end to end, including key validation, duplication, ordering, cancellation, and expiry. Verify path independence rather than counting two services on one ISP as redundant.

**Promote when:** combined delivery reliability improves materially at acceptable latency and operational cost.

**Kill when:** path latency exceeds useful warning opportunity or maintenance/key management creates more failure risk than redundancy value.

### E18 — LLM-assisted operations outside the decision path

**Extends:** reporting/operations only.

**Hypothesis:** an LLM grounded on immutable ledger records can reduce operator time for draft post-event reports, regression summaries, and log triage.

**Absolute boundary:** no phase picking, association, source estimation, magnitude, ground-motion forecasting, policy decision, alert suppression/issuance, model promotion, or protective control.

**Experiment:** generate drafts from a fixed event bundle with mandatory source pointers; measure factual error, unsupported inference, omitted failure, and operator editing time.

**Promote when:** factual-error and omission rates meet a registered low threshold, all claims trace to retained evidence, and human approval remains mandatory.

**Kill when:** drafts invent or silently alter scientific numbers, overstate qualification, or save insufficient operator time.

### E19 — Active learning for analyst labeling

**Extends:** Iteration 1.5 and 4.

**Hypothesis:** uncertainty/diversity-based selection can spend scarce analyst time on the waveform intervals most likely to improve or falsify the picker.

**Experiment:** compare random sampling, error-stratified sampling, and active selection under a fixed analyst-hour budget. Keep the final holdout inaccessible to the selector.

**Promote when:** protected continuous-stream metrics improve per analyst hour without narrowing the label distribution to model-preferred cases.

**Kill when:** selection bias harms calibration or the bookkeeping burden exceeds the label savings.

### E20 — Causal multi-station waveform model

**Extends:** Iterations 4–6.

**Hypothesis:** a small causal network model that shares early waveform features across stations can jointly improve detection, association, and source posterior before conventional picks stabilize.

**Constraint:** it remains a challenger beside explicit pick/association/source products. It must expose station contributions, causal input age, uncertainty, and failure under station/provider loss.

**Experiment:** compare against the same evidence budget and timestamps as the modular baseline; use station blinding, provider holdout, and concurrent-event tests.

**Promote when:** end-to-end warning utility improves with calibrated outputs, bounded latency, and interpretable evidence attribution.

**Kill when:** it succeeds only by learning fixed station/event priors, fails under topology change, or cannot preserve multiple event hypotheses.

## Adoption workflow

1. Create an experiment record from `templates/EXPERIMENT_RECORD_TEMPLATE.md` before running.
2. Pin code, model, data, reference, and license/FTO provenance.
3. State the causal information available at every output time.
4. Run against simple and current-production baselines with paired evidence.
5. Report all registered slices, resource/latency cost, calibration, and negative results.
6. Apply promote/continue/kill criteria without rewriting them after holdout inspection.
7. Keep killed experiments and counterexamples in the record.
8. Promotion requires production-interface equivalence, deterministic/reference replay, security/provenance review, regression gates, and prospective candidate evaluation.

<!-- END docs/07-experimental-ideas.md -->

---

<!-- BEGIN REVIEW_NOTES.md -->

# Technical Review Notes

_Review completed: 2026-08-12._

## 1. Scope

The uploaded Markdown package was reviewed as a planning workspace for a coding agent, not as an implemented EEW system. The review covered:

- internal consistency;
- scientific evaluation design;
- critical-path architecture;
- data and storage realism;
- implementation sequencing;
- licensing, patent/FTO, security, and governance;
- current standards and reference projects;
- prompts and templates needed for agent continuity.

No benchmark was run and no system performance is claimed. Legal comments are engineering risk controls, not legal advice.

## 2. Most important corrections

### 2.1 First region is evidence-selected

The prior direction preferred California while the risk register acknowledged that public streams might not expose the strong-motion and latency characteristics needed by the plan. The revised documents require an Iteration 0 comparison of actual public providers, channels, packetization, latency, continuity, metadata, truth data, and terms before selecting a region.

### 2.2 Modular monolith before microservices

The prior architecture implied a brokered pipeline from the start. That creates latency, state, deployment, and debugging costs before scale is known. The revised plan uses:

- a separate raw-capture sidecar;
- one modular Rust scientific core with bounded in-process queues;
- a separate external distribution gateway;
- a separate reference-client service/UI.

Service splits require a measured fault-containment, scaling, hardware, trust, or licensing reason.

### 2.3 Raw capture is not the event ledger

The prior “event-source every input” language was impractical for high-rate waveform data. The revised design separates:

- compressed immutable transport chunks and manifests;
- a canonical semantic decision ledger referencing raw evidence.

This retains replay/auditability without representing every sample as a database event.

### 2.4 Direct observed motion bypasses association

The previous diagram routed all observations through the associator before the observed-motion tracker. That defeated the purpose of a PLUM-like path. The revised dataflow allows calibrated strong-motion envelopes to produce observed-motion products even if source association or magnitude fails.

### 2.5 Source products and ground-motion products are fused separately

A direct observed-shaking field is not a source solution. The revision separates:

- source-product management;
- source-based ground-motion forecasting;
- direct observed-motion nowcasting;
- ground-motion product fusion;
- alert-policy decisions.

### 2.6 Event lifecycle and alert action are different state machines

The prior alert-state list mixed lifecycle (`preliminary`, `final`) with actions (`expanded`, `downgraded`). The revised plan defines an event lifecycle and separate alert actions such as issue, escalate, expand, downgrade, cancel, and expire.

## 3. Evaluation changes

### 3.1 Gate classes

Added:

- engineering invariants;
- research targets;
- public-candidate gates;
- sentinel metrics.

This prevents early iterations from being blocked by statistically impossible rare-event claims while keeping those outcomes visible.

### 3.2 Latency clocks

Added separate timestamps for:

- packet arrival containing first evidence;
- normalization;
- accepted pick;
- hypothesis;
- source product;
- ground-motion product;
- policy;
- publication;
- client receipt;
- first visual frame;
- first audible sample.

Added evidence age at decision. Removed RTT/2 as a claimed one-way latency estimator for uninstrumented clients.

### 3.3 Reference uncertainty

Reviewed catalogs are now treated as versioned references with uncertainty and revisions. Magnitude scales must remain explicit. Phase labels are stratified by analyst, network, derived, and weak-label quality. Ground-motion truth requires a frozen instrumental processing pipeline.

### 3.4 Calibration and rare events

Coverage is evaluated with interval sharpness. Ground-motion classification adds precision, recall, AUPRC, Brier/log score, and utility rather than relying on F1 alone. Large-event percentages are sentinel/research targets with exact sample counts. False-event claims use exposure and upper confidence bounds rather than “zero in three years” as a qualification.

### 3.5 Warning opportunity

Replaced a single ambiguous “earliest physically possible decision” with registered evidence-constrained oracle rules and required both all-site and opportunity-conditioned outcomes.

### 3.6 Determinism

Bitwise determinism now applies to the canonical decision ledger on a pinned platform, not incidental logs or wall-clock metric records. Cross-platform decisions use registered tolerances and explicit decision-boundary analysis.

## 4. Implementation-plan changes

- Added a capture spike in Iteration 0.5 so long-lead evidence can accumulate before the science pipeline is complete.
- Added tiered retention and realistic storage arithmetic. The stress profile’s sample values alone are roughly 189 TB/year uncompressed.
- Added a requirement to evaluate mature EarthScope `libslink` and `libmseed` rather than casually reimplementing complex standards.
- Changed phase-picking scope to a classical baseline plus the strongest justified learned challenger; a second learned model is optional rather than mandatory.
- Clarified causal, passband-limited real-time response correction.
- Moved security, CI, and capture into standing lanes while retaining a later qualification iteration.
- Replaced a permanently frozen multi-year system with side-by-side frozen candidate lineages.
- Made protocol/client work possible against versioned simulators without forcing a broker into the scientific critical path.
- Rewrote the repository goal prompt to be path-independent, bounded, and evidence-driven.

## 5. Technical-reference changes

Added or strengthened references for:

- FDSN SeedLink 4, miniSEED 3, StationXML, and source identifiers;
- EarthScope `libslink`, `libmseed`, SeedLink service, and MUSTANG;
- CAP 1.2;
- operational ShakeAlert performance and synthesized testing;
- Earthworm, SeisComP, SED-EEW, PRESTo, GlobalQuake, and JMA;
- SeisBench, PhaseNet, EQTransformer, PyOcto, GaMMA, GLASS3, Qseek, REAL, NonLinLoc, and ObsPy TauP;
- TEAM, FinDer, real-time GNSS, QuakeFlow, ShakeMap, OpenQuake, PLUM, OpenEEW, EEWD, Swarm, and DAS.

Each entry now states what it is useful for and what must not be inferred from it.

## 6. Licensing and governance changes

- Added two coherent licensing strategies: Apache-2.0 clean-room core or integrated copyleft platform.
- Clarified that process separation is not an automatic GPL/AGPL safe harbor.
- Added patent/FTO risk and clean-room limitations.
- Added machine-readable provenance fields, SPDX/SBOM/reproducible-build controls, signed release manifests, model/data records, and incident governance.
- Added privacy controls for saved locations and community sensors.
- Reframed release stages from offline research through public experimental service and separate automated protective action.

## 7. Experimental-idea corrections

- Direct observed motion no longer claims it “never saturates”; source-estimator saturation is avoided, but sensors and telemetry can still fail.
- Conformal coverage is conditioned on exchangeability/related assumptions and cannot be advertised as drift-proof.
- Distance-monotonic ground motion is restricted to homogeneous baseline tests rather than treated as a universal invariant.
- HVSR is treated as a candidate feature rather than a direct site-amplification measurement.
- Community/phone feeds require an authorized legal API before experimentation.
- DAS benefit is described as seconds to tens of seconds in favorable geometry, not minutes by default.
- Added active-learning and causal multi-station challenger ideas.

## 8. Added agent-operability files

Added templates for:

- `STATUS.md`;
- architecture decisions;
- experiments;
- benchmark reports;
- incident reports.

Added deterministic tooling to rebuild `FULL_PLAN.md` and validate internal Markdown links.

## 9. Remaining decisions

The revised package intentionally does not decide:

- the first region;
- the final license strategy;
- provider permissions;
- the public alert/automation acceptable-rate thresholds;
- exact raw-retention duration;
- whether real-time strong motion and GNSS are sufficient in the selected region;
- the standards-library integration choice;
- the operator/funding model.

Those require measurements, legal review, or governance decisions. A planning document should not manufacture the answers.

<!-- END REVIEW_NOTES.md -->

---

<!-- BEGIN templates/STATUS_TEMPLATE.md -->

# Project Status

## Current iteration

- Iteration:
- Bounded milestone:
- Owner:
- Started:
- Last updated:

## Current claim and release stage

- Release stage: R0 / R1 / R2 / R3 / R4 / R5
- Active region package:
- Active candidate lineage:
- Unsupported tracks or degraded modes:

## Gates

| Gate ID | Class | Verdict | Evidence class | Result path | Notes |
|---|---|---|---|---|---|

## Evidence produced in the latest session

- Code commit:
- Benchmark command:
- Corpus/version:
- Model/configuration hashes:
- Hardware/profile:
- Machine-readable result:
- Human-readable report:

## Open blockers

| Blocker | Type: data/physics/science/engineering/license/security/operations | Owner | Next evidence/decision |
|---|---|---|---|

## Standing lanes

- Capture health:
- Replay/CI health:
- Security/dependency state:
- Provider changes:

## Risks changed

- Risk ID:
- Change:
- Evidence:

## Next bounded action

One action that can close an evidence loop:

<!-- END templates/STATUS_TEMPLATE.md -->

---

<!-- BEGIN templates/ADR_TEMPLATE.md -->

# ADR-NNNN — Decision title

- Status: proposed / accepted / superseded / rejected
- Date:
- Decision owners:
- Related iteration/gates/risks:
- Supersedes:

## Context

State the assumption, evidence, constraints, region, workload, and why a decision is required now.

## Decision drivers

- Scientific effect:
- Critical-path latency:
- Reliability/failure containment:
- Determinism/replay:
- Licensing/data/patent/FTO:
- Security/privacy:
- Operational cost and staffing:
- Migration/compatibility:

## Options considered

### Option A

Description, evidence, advantages, disadvantages, failure modes, and estimated cost.

### Option B

Description, evidence, advantages, disadvantages, failure modes, and estimated cost.

## Decision

State the selected option and exact scope. Do not claim evidence not available.

## Consequences

### Positive

### Negative

### Unknown/residual risk

## Validation and rollback

- Registered benchmark/gate:
- Success criterion:
- Failure/rollback trigger:
- Compatibility plan:

## Provenance

List source standards, papers, repositories, licenses, provider terms, and retained evidence.

<!-- END templates/ADR_TEMPLATE.md -->

---

<!-- BEGIN templates/EXPERIMENT_RECORD_TEMPLATE.md -->

# EXP-NNNN — Experiment title

- Status: proposed / running / promoted / continued / killed
- Owner:
- Date registered:
- Related iteration/gates/risks:
- Evidence class:

## Hypothesis

A falsifiable statement.

## Causal information budget

State exactly which samples, timestamps, station metadata, prior products, and future context are available at each output time.

## Baselines

- Simple baseline:
- Current candidate/production baseline:

## Data and splits

- Corpus/version:
- Development split:
- Protected holdout:
- Leakage checks:
- Reference-label limitations:

## Metrics and slices

### Primary

### Secondary

### Protected slices

## Resource and latency budget

- Hardware/profile:
- Maximum queue/batch wait:
- Memory/CPU/GPU budget:
- Required fallback:

## Calibration and uncertainty test

## Failure-mode tests

## Promote criteria

## Continue criteria

## Kill criteria

## Provenance and rights

- Code/model/weights:
- Data/provider terms:
- License expression:
- Patent/FTO notes:

## Results

Complete only after execution. Include commands, hashes, machine-readable result, confidence intervals, all slices, failures, and regressions.

## Decision

Do not rewrite the registered criteria after seeing holdout outcomes.

<!-- END templates/EXPERIMENT_RECORD_TEMPLATE.md -->

---

<!-- BEGIN templates/BENCHMARK_REPORT_TEMPLATE.md -->

# Benchmark report — title

## Identity

- Date:
- Gate IDs:
- Code commit/build provenance:
- Candidate lineage:
- Model/preprocessing/calibration versions:
- Configuration/coefficient/schema hashes:
- Corpus and split version:
- Evidence class:
- Reference-data version:

## Workload and hardware

- Region/provider/station inventory:
- Channel/sample-rate profile:
- CPU/GPU/RAM/OS:
- Inference provider and precision:
- Queue/batch/reorder settings:
- Clock synchronization and uncertainty:

## Registered command

```text
command
```

## Primary results

| Metric | Threshold | Estimate | 95% interval | Sample/exposure | Verdict |
|---|---:|---:|---:|---:|---|

## Registered slices

Include every protected slice, including regressions and insufficient-evidence rows.

## Latency decomposition

Report available boundaries from `docs/02` and evidence age at decision.

## Calibration and sharpness

## Failures and counterexamples

Link canonical decision traces and raw-capture references where permitted.

## Comparison with baselines and prior candidate

Use paired common evidence and effect-size intervals.

## Reference limitations

## Resource regressions

## License/provenance/security changes

## Verdict and next bounded action

<!-- END templates/BENCHMARK_REPORT_TEMPLATE.md -->

---

<!-- BEGIN templates/INCIDENT_REPORT_TEMPLATE.md -->

# Incident report — title

- Severity:
- Start/end time:
- Detection time/method:
- Affected candidate/region/clients:
- Public/test/automation impact:
- Status:

## Summary

## Timeline

Use immutable ledger/capture references and distinguish event time, processing time, and discovery time.

## Scientific and operational impact

- Events/alerts missed, false, duplicated, late, cancelled, or stale:
- Data/capture loss:
- Availability/exposure exclusion:
- Privacy/security impact:

## Root cause

Separate upstream, physics/data, scientific model, software, infrastructure, configuration, and human factors.

## Containment and recovery

## Evidence preserved

## Candidate-lineage validity

State whether prospective exposure before/during/after the incident remains usable and why.

## Corrective actions

| Action | Owner | Due | Verification gate |
|---|---|---|---|

## Public communication and claim corrections

<!-- END templates/INCIDENT_REPORT_TEMPLATE.md -->

---
