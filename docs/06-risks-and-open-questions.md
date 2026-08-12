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
