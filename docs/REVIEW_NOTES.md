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
