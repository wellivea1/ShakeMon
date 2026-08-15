# AGENTS.md

## Mission

Build and evaluate an experimental open-source earthquake early warning platform that is more scientifically defensible, operationally robust, and feature-complete than the archived GlobalQuake 0.11.0 implementation.

The system is intended to ingest legally accessible real-time seismic and geodetic data, derive causal observations, maintain multiple event hypotheses, estimate evolving source and ground-motion products, issue signed revisioned experimental decisions, and support a cross-platform reference client. It remains experimental until the applicable prospective, independent-review, legal, and operational gates are met.

## Mandatory working method

Work through successive bounded, evidence-backed milestones in the current
iteration and dependency order from
`internal/planning/03-iterative-build-plan.md`. A bounded milestone is a
reviewable commit unit, not a session stopping rule. After its evidence, gates,
status update, and commit are complete, continue immediately to the next
unblocked matrix item.

Continue until the repository is software-complete under
`internal/implementation/software-completion-matrix.md`, every remaining item
is explicitly externally blocked, or a hard execution-environment limit makes
further work impossible. A routine checkpoint, successful gate, or completed
commit is not by itself a terminal condition.

The following standing lanes may continue across iteration boundaries because stopping them would destroy evidence or security:

- legally permitted raw transport capture and integrity monitoring;
- CI, deterministic replay, gate tooling, and corpus maintenance;
- urgent dependency, credential, signing, and security remediation;
- documentation/schema fixes needed to keep current work reproducible.

Do not start a future scientific feature merely because the current iteration is difficult or blocked.

Before changing code, read:

- `README.md`;
- this file;
- `internal/STATUS.md`, if present;
- `internal/planning/01-direction-and-architecture.md`;
- `internal/planning/02-evaluation-goals.md`;
- `internal/planning/03-iterative-build-plan.md`;
- `internal/planning/04-technical-references.md`;
- `internal/planning/05-licensing-and-governance.md`;
- `internal/planning/06-risks-and-open-questions.md`;
- `internal/planning/07-experimental-ideas.md` when relevant;
- `internal/planning/08-detection-and-phase-picking-evidence-plan.md` before
  detector or picker implementation;
- `internal/planning/09-validation-datasets-and-corpus-plan.md` before corpus,
  model-training, threshold, or protected-test work;
- `internal/planning/10-independent-streaming-dsp-review-plan.md` before the
  protected detector/picker comparison;
- accepted ADRs;
- the latest benchmark, regression, incident, and prospective-scorecard reports.

The `internal/` tree is canonical project record material and is deliberately
excluded from future public source archives. Do not duplicate it into a generated
aggregate document.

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

Do not weaken a threshold after viewing protected outcomes. Use the gate classes
and `pass`, `fail`, or `insufficient evidence` rules in
`internal/planning/02-evaluation-goals.md`.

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

If `internal/STATUS.md` is absent, create it from
`internal/templates/STATUS_TEMPLATE.md`.

Use:

- `internal/templates/ADR_TEMPLATE.md` for decisions;
- `internal/templates/EXPERIMENT_RECORD_TEMPLATE.md` for challengers;
- `internal/templates/BENCHMARK_REPORT_TEMPLATE.md` for gates;
- `internal/templates/INCIDENT_REPORT_TEMPLATE.md` for live/shadow failures.

Before ending work, update `internal/STATUS.md` with:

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
- `internal/STATUS.md` identifies the next bounded action;
- internal records remain consistent with accepted ADRs and the publication
  boundary in `internal/policies/PUBLISHING.md`.
