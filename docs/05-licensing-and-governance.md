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
