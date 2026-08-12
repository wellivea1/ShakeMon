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
