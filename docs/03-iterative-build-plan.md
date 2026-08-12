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
