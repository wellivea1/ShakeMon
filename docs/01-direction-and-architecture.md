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
