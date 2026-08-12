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
