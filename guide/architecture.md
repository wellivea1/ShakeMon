# How ShakeMon fits together

[Guides](README.md) · [Development →](development.md)

ShakeMon has a Rust scientific core, a background service and a separate native
console. It starts as a modular application on one host, with bounded queues
and explicit failure states. There is no operational broker, database cluster
or qualified public feed to deploy.

## Follow the data

Depending on the selected development mode, the path looks like this:

```mermaid
flowchart LR
    Input[Waveforms and metadata] --> Capture[Original capture and integrity]
    Capture --> Rust[Rust admission and causal processing]
    Rust --> Motion[Station motion]
    Rust --> Picks[Development detections and picks]
    Picks --> Source[Development source estimates]
    Motion --> Backend[Background service and revisioned state]
    Source --> Backend
    Backend --> Console[Native console]
```

Not every mode enables every producer. In particular, direct observed motion
does not require an associated source. Source predictions and motion fields
remain separate tracks with their own original inputs.

Raw transport capture and the semantic decision ledger have different owners.
Capture preserves the payload and arrival/session/clock metadata. Scientific
products and decisions carry their own identities, revisions and provenance.

## Three executables

| Executable | Responsibility |
| --- | --- |
| [`eewd`](../apps/eewd/) | Owns the background service, replay state and explicitly enabled acquisition/processing modes |
| [`eew-console`](../apps/eew-console/) | Displays the service's products through the native egui/wgpu interface |
| [`eewctl`](../apps/eewctl/) | Validates configuration and inspects captures, diagnostics and retained records |

The console can close or reconnect without becoming the scientific authority.
The [local protocol](../schemas/local-client/v3/README.md) carries bounded
snapshots and deltas; optional [development signing](reference/local-service.md#optional-development-signing)
authenticates an explicitly pinned sender.

## Time and provenance are part of the data

Original counts, channel identities and metadata epochs remain traceable through
processing. Unknown units, unsupported responses, gaps, stale metadata and
timing problems produce explicit unavailable or degraded states.

Sample UTC, host receipt UTC, process-monotonic durations, backend publication
and client validation are distinct boundaries. Historical replay does not
measure live delivery latency. See [reading the data](reading-the-data.md#clocks-answer-different-questions)
for the practical interpretation.

Current station-product schema 3 retains compatible readers for earlier released
schemas. Released capture formats 1 and 2 remain readable. Format upgrades do
not rewrite immutable input evidence.

## Find the code

| Area | Packages |
| --- | --- |
| Validated identities, times and records | [`eew-domain`](../crates/eew-domain/) |
| SeedLink, miniSEED and StationXML admission | [`eew-ingest`](../crates/eew-ingest/) |
| Immutable capture, manifests and integrity | [`eew-capture`](../crates/eew-capture/) |
| Configuration, orchestration, causal processing and replay | [`eew-core`](../crates/eew-core/) |
| Shared versioned scientific products | [`eew-products`](../crates/eew-products/) |
| Candidate detection, onset refinement and phase assessment | [`eew-detect`](../crates/eew-detect/) |
| Detector-input integration and station products | [`eew-station`](../crates/eew-station/) |
| Development association and fixed-depth source fitting | [`eew-source`](../crates/eew-source/) |
| Sessions, product state, journal and waveform viewports | [`eew-backend`](../crates/eew-backend/) |
| Local messages, commands, lifecycle and reducers | [`eew-protocol`](../crates/eew-protocol/) |
| Deterministic rendering and presentation transforms | [`eew-viz`](../crates/eew-viz/) |
| Bounded offline geographic context | [`eew-map-context`](../crates/eew-map-context/) |
| Offline references and evaluation tools | [`research/eew-reference`](../research/eew-reference/) |
| Repository checks and parser harnesses | [`xtask`](../xtask/) and [`fuzz`](../fuzz/) |

Python is used for offline research, calibration/reference work and
non-authoritative tooling. It is not a production inference fallback. No LLM
participates in picking, association, estimation, forecasting or alert policy.

For exact payload definitions, use the [contract reference](reference/README.md).
