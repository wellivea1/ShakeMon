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
