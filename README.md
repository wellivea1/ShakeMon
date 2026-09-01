# Experimental EEW Groundwork

This repository contains the Rust implementation foundation for an experimental
open-source earthquake early-warning research platform. It includes bounded
SeedLink, miniSEED, and StationXML admission; immutable capture and deterministic
replay; typed causal waveform processing and station health; an authoritative
headless backend and versioned local protocol; a native historical-playback
console; and bounded candidate-detection, onset-refinement, and P/S assessment
paths that can publish experimental detection and pick products from a verified
session.

Those detector thresholds are deliberately **unselected**. No real-data method
comparison, tuning, accuracy, warning-time, or operational-latency claim has
passed its scientific gate. The console can inspect validated station
detection/pick products in Products and Stations and can align their retained
crossing/onset times to waveform lanes only through current schema-3 exact contributing
source identities; it does not turn them into an event. Association, location,
magnitude, ground-motion/intensity production, scientific alert decisions,
public feeds, and protective automation remain absent. Nothing here provides
earthquake warnings or is qualified for safety decisions. The authorized
release stage is **R0 - offline research** for project researchers and research
operators.
Use official native alerts as the primary source where available.

Current candidate/pick schema 3 carries a validated process-local timeline with
disjoint observation accumulation, preprocessing compute, adapter handoff, and
adapter compute intervals. The local client separately records that backend
publication at the bounded state-writer admission point using unqualified host
UTC plus process-local monotonic time. One-way delivery remains unavailable
because the backend and client clocks are not monitored as a disciplined pair;
the client does not subtract replay generation time or claim live latency.

The implemented path is deliberately non-scientific:

```text
committed synthetic bytes, a permitted historical archive object, or an explicitly permitted SeedLink session
-> validated RawTransportRecord
-> bounded in-process channel
-> immutable versioned chunk
-> versioned manifest and SHA-256 integrity
-> read-back byte verification
-> strict post-capture waveform admission and per-stream data age
-> exact StationXML epoch join with original digital samples preserved
-> project-owned response-stage model with exact snapshot/parser lineage
-> SI-typed sensitivity-scaled samples or an explicit non-physical reason
-> bounded component wait, orientation geometry, continuity, and eligibility
-> causal digital-health assessment
-> optional explicitly configured causal passband filter with visible warmup
-> optional registered-subset causal response correction as a separate passband-limited product
-> optional stable causal integer downsampling of corrected values on the admitted station-local phase
-> optional metadata-derived transformation of a complete resampled triad to Z(up)/N/E
-> optional bounded rolling centered zero-lag correlations among canonical Z/N/E axes
-> typed detector-input frames with explicit reset, timing, unit, and lineage state
-> bounded unselected candidate detection, AIC refinement, and P/S assessment
-> experimental detection/pick envelopes in the authoritative backend ledger
-> versioned events and JSON result
-> verified deterministic original-time, accelerated, or stepped replay
-> canonical input ledger referencing capture hashes without raw payload bytes
```

Its results are synthetic/fault-injection, component-only, or explicitly
historical scientific replay evidence. Historical archive execution exposes a
complete record no earlier than its decoded end and supports no transport-
latency claim. These results establish software groundwork, not accuracy,
warning time, provider latency, availability, or operational qualification.

## Workspace

- `crates/eew-domain` contains validated identity, time, evidence, version, and
  record invariants without filesystem, network, or Tokio coupling.
- `crates/eew-capture` implements the version-1 opaque envelope, immutable
  writes, manifests, hashes, read-back verification, and a separate strict
  capture-run ledger with ordered admission/resolution chains and explicit
  non-guessing recovery. Its claim-aware ledger-v2 successor binds execution
  mode, evidence class, provider-contact state, and an optional activation
  registration consistently while retaining strict version-1 readers. A
  separate bounded acquisition-exposure ledger records value-free received,
  pre-admission, tee, reconnect/resume, continuity, and shutdown dispositions
  in an immutable chain without raw payload, paths, credentials, or free-form
  peer errors. Its separately constructible format-2 component packs as many
  as 256 exact opaque records or 16 MiB of original payload into one bounded
  zlib-compressed, content-addressed chunk plus a content-addressed manifest.
  Strict readers retain clock, session, resume, reconnect, continuity, parser,
  and exposure-event provenance; reject noncanonical JSON, over-expansion,
  trailing members, hash/offset disagreement, duplicates, and unknown storage;
  and explicitly dispatch unchanged format-1 objects. The closed-chunk writer
  is not selected by configuration or a provider path and supplies no live,
  performance, latency, availability, scientific, or warning claim.
- `crates/eew-core` owns strict configuration, injected clocks, bounded
  orchestration, the shared SeedLink-to-capture runtime, fixture execution,
  a bounded component-only priority-verifier/off-path-persistence tee,
  and a separately constructible injected-local claim-aware composition that
  binds the reservation-aware multi-inflight tee to the acquisition-exposure
  ledger, duplicate/conflict registry, ordered authorization frontier,
  pre-read exposure-event reserve, continuity invalidation, and exact three-way
  final cross-check,
  deterministic replay ordering/pacing, canonical input-ledger version 1,
  exact waveform/metadata joining, bounded causal complete-record archive
  scheduling and final flush, typed sensitivity scaling, local doctor checks,
  causal digital-health state, bounded causal passband state, the
  registered bounded causal response-correction boundary, and stable causal
  integer downsampling of corrected physical samples, plus a bounded
  StationXML direction-cosine transform to separately typed Z(up)/N/E vectors
  and bounded observation-only centered zero-lag component correlations.
- `crates/eew-products` owns the versioned source, arrival, ground-motion,
  detection-candidate, and phase-pick contracts shared by producers and
  clients, including compatible readers for released station-product schemas
  and schema-3 disjoint station-processing timing.
- `crates/eew-detect` implements two interpretable causal candidate methods
  with unselected thresholds, AIC onset refinement, and explicit P/S assessment
  outcomes for engineering tests; its released record paths remain compatible
  re-exports of the neutral product contracts.
- `crates/eew-station` connects detector-input frames to those narrow scientific
  components while preserving reset, timing, unit, health, and processing
  lineage, and builds protocol product envelopes without selecting a method.
- `crates/eew-protocol` defines the versioned snapshot/delta, command, product,
  lifecycle, journal, and client-reducer contract used across the local process
  boundary, including an observed backend writer-admission boundary and a
  client-local timing sidecar that keeps cross-process delivery unavailable
  until both endpoint clocks are qualified.
- `crates/eew-viz` owns pure deterministic rendering primitives and the
  client-local regional `MapCameraState`/display transform. The fitted fallback
  keeps one ground scale, validates CRS/viewport/DPI bounds, refuses unsupported
  antimeridian and high-latitude extents explicitly, and has no file/network,
  geocoder, or scientific-authority path. Scalar fields, arrival contours,
  rupture/station/pin marks, graticule/scale chrome, and admitted offline
  context rendering have separate modules; the context renderer clips and
  rasterizes bounded geometry, preserves administrative-boundary patterns,
  collision-culls bounded place labels, and exposes a client-owned one-entry
  projected render cache. The existing `map` exports remain as a compatibility
  facade.
- `crates/eew-map-context` owns the versioned, bounded source/style/package
  manifest admission and quantized-JSON decode boundary for local GIS context. It admits only an
  explicitly allowlisted local format/style pair with exact hashes, CRS/bounds,
  rights/attribution, provenance, safe relative paths, and caller-selected hard
  resource ceilings. It performs no file or network I/O; separate verifiers
  check exact style and package bytes before a strict decoder checks source
  indices, retained attributes, layer/geometry compatibility, closed rings,
  signed-microdegree bounds, and exact feature/point/label counts. A
  separate source-inventory contract pins Natural Earth Vector `v5.1.2` commit
  `f1890d9f152c896d250a77557a5751a93d494776`, five 1:110m GeoJSON inputs,
  the upstream terms file, per-file hashes, retained attributes, theme-version
  differences, and deterministic build parameters. The source GeoJSON is not
  committed; the exact 417,285-byte derived offline package, manifest, semantic
  style, and build recipe are committed. This crate still owns no I/O or
  renderer; `eew-viz` consumes only its fully decoded value, and context data
  has no scientific authority.
- `crates/eew-backend` owns replay time, verified historical sessions, product
  state, the revision journal, bounded waveform viewports, and synthetic
  detector/picker publication through the same ledger a client consumes.
- `crates/eew-ingest` preserves complete bounded SeedLink 3/4 frames, admits
  strictly checked miniSEED 2/3 waveform records, provides deadline-bounded
  SeedLink connection/reconnect primitives, and indexes bounded exact
  StationXML 1.2 channel epochs with explicit calibration support and retained
  project-owned poles/zeros, coefficient, FIR, gain, and decimation stages.
- `apps/eewd` retains schema-1/2 provider-disabled compatibility, prepares the
  strict empty schema-3 raw/ledger topology in no-connect dry-run mode, and
  refuses non-dry schema-3 acquisition because the application supplies no
  injected transport. The reusable Package-B owner is network-locked and is
  exercised only by project-authored fixtures. Package C adds a mandatory,
  bounded continuity-command fan-out and wires the StationXML owner as its only
  active consumer; future waveform/station/science/policy slots remain inert.
  `eewd` also serves the local
  authoritative backend used by the console and owns a separately bounded
  StationXML pin-before-normalization worker seam: production activation and
  provider contact remain configuration-forbidden, while injected fixture tests
  exercise generation invalidation and acknowledgement, durable-capture
  continuity, staleness, rollback, restart, and queue overload without external
  network access.
- `apps/eew-console` is the native client projection for deterministic and
  verified historical playback. Its Products and Stations views render
  validated station detection and phase-pick products with lifecycle,
  threshold, input, and picker provenance while refusing unsupported payload
  schemas. It retains the fitted map camera as presentation-only state and
  exposes its profile, scale, context identity, and typed refusal text
  accessibly. A cancellable one-shot background worker admits and decodes the
  compiled-in package without runtime file or network I/O; context is painted
  below science with persistent Natural Earth attribution and a visible toggle.
  Loader/renderer failure falls back to the byte-exact no-basemap scientific
  scene. The console does not associate, estimate, warn, or author scientific
  state.
- `apps/eewctl` validates configuration, prepares and diagnoses the schema-3
  topology without network access, exercises legacy local fixture capture and
  verification, exposes an inspect-only four-way restart classification, and
  refuses provider capture because the Package-D application owner is
  injected-only and the separate live-activation gates are not satisfied. It
  normalizes one exact verified capture against an explicitly provenanced
  StationXML snapshot, assembles bounded component windows from verified
  captures, optionally filters sensitivity-scaled physical samples under an
  explicit passband, optionally produces a separately typed correction for the
  registered analog response subset, optionally downsamples that corrected
  product by an exact bounded integer ratio, optionally transforms a complete
  supported resampled triad to canonical axes, optionally observes rolling
  pairwise canonical-component correlations, runs bounded capture replay, and
  independently verifies canonical ledgers.
- `xtask` provides cross-platform formatting, lint, test, documentation,
  dependency-policy, and CI commands.
- `fuzz` contains a separate locked cargo-fuzz package and synthetic parser
  corpus; ordinary CI also runs its deterministic stable smoke harness.

The initial deployment shape is a single-host modular monolith. Configuration
schemas 1 and 2 remain strict readers only with provider execution disabled.
Schema 3 selects only `reserved_multi_inflight`: it binds equal priority and
persistence queues to one finite in-flight bound, retains every duration,
record, byte, file, reconnect, staging, warning, stop, and operator-reserve
ceiling, and caps queued payload representation at 256 MiB. It also binds a
separate raw root and ledger parent with fixed capture-run-ledger-v2,
acquisition-exposure-v1, and application-diagnostics-v1 children. This is a
software safety contract, not a throughput, latency, provider-rights, or
operational-capacity claim. There is no
broker, database cluster, microservice topology, plugin framework, or
operationally qualified provider service.

A separate component-test tee durably admits one stamped immutable record, then
offers the same `Arc<RawTransportRecord>` first to a bounded non-scientific
fingerprint verifier and second to bounded off-path format-1 persistence. Both
offers are zero-wait and every full, closed, failed, persisted, verified, or
shutdown-incomplete outcome is retained in a separate hash-chained run ledger.
The raw and ledger stores must expose stable unequal opaque identities, and
version 1 admits only component-only or synthetic fault-injection evidence.
Normal shutdown drains within a registered monotonic deadline; a timeout leaves
the ledger open for explicit recovery that never guesses branch success and
retains the shutdown-incomplete count. A stronger cross-check binds every
persisted receipt to the exact captured payload and all stamped transport
metadata. The lower-level tee does not itself own transport or resume state.
The Package-B injected acquisition owner now composes it with one session,
speculative and durable sequence trackers, a durable resume cursor, a bounded
pending map, continuity generation, and shutdown state. Only an ordered
`acquisition_committed` resolution advances durable sequence/resume state,
captured counters, or the returned downstream commit boundary. Package C makes
the downstream boundary mandatory: every committed record carries its
generation, and every branch/storage/sequence/conflict invalidation carries a
stable cause, exposure ordinals, previous/next generation, last durable record
and cursor when available, and coherent effective time. A bounded deterministic
fan-out requires exact acknowledgement from each registered consumer within the
configuration-bound finite admission timeout before a later-generation commit
becomes visible; failure or timeout poisons the hub and stops acquisition. This
still does
not establish provider rights, feed normalization, throughput, latency,
crash-durability, complete-exposure, scientific, warning, or operational
evidence.

Capture-run-ledger version 2 is a separate successor schema, not an in-place
upgrade. An injected-local context accepts only synthetic or component evidence
and cannot claim provider contact. A registered-live context requires
prospective evidence plus one structurally validated activation ID/hash and
derives `provider_contacted = true`; callers cannot set those facts separately.
Every admission and resolution binds the exact version-2 start hash, and all
summaries still fix complete exposure, scientific processing, and warning
capability to false. The version-dispatching reader returns version-1 evidence
in its original type and never upgrades old claims. This package exercises both
contexts with local fixtures only. The Package-B owner consumes the injected
context and rejects both network-labelled transport and registered-live mode
before constructing its ledgers; it does not validate provider rights or
contact a provider.

## Quick start

The workspace uses Rust 2024 and pins Rust 1.97.0.

```text
cargo build --workspace
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
cargo run -p eewd -- --dry-run
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml config validate --json
cargo run -p eewd -- --config config/reserved_multi_inflight.example.toml --dry-run
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml provider inspect --json
```

The example configuration keeps real-provider connections and live StationXML
execution disabled and resolves capture storage through the platform data
directory. Repeating the same fixture capture in one directory fails explicitly
as a duplicate and does not overwrite the immutable first record. The local
doctor reports this fail-closed metadata activation state; enabling it is
rejected before runtime until provider, rate-limit, and security authorization
exist.

[`config/seedlink.example.toml`](config/seedlink.example.toml) remains a
disabled, credential-free schema-2 compatibility profile; changing it to
enabled is rejected. [`config/reserved_multi_inflight.example.toml`](config/reserved_multi_inflight.example.toml)
is the network-free schema-3 fixture. Its dry run creates or verifies only an
empty raw root and an empty ledger parent with the three fixed children. Storage
preparation rejects root equality or containment, repository overlap,
symlinks/junctions/reparse points, aliases, unstable identities, read-only roots,
partial child creation, unexpected objects, and nonempty inspect/recover state.
It never chooses the newest object or deletes, rewrites, moves, truncates, or
promotes retained data.
The application owner stops injected intake, reconciles and resolves admissions,
drains workers and continuity consumers, verifies raw/ledger/exposure cross-links,
then persists one immutable final diagnostic. Restart is inspect-only: it reports
clean finalized, recoverable incomplete, conflicting/corrupt, or
unknown/unregistered state and performs no recovery mutation.

A structurally complete `registered_live` schema-3 profile additionally requires
prospective evidence plus an activation-registration ID, absolute path, and
canonical SHA-256. Parsing those fields neither validates provider rights nor
authorizes execution. Both applications still refuse provider capture before
transport construction: the Packages B-D ownership chain accepts injected local
fixtures only while the separate Package-E activation gates remain unsatisfied.

The public core now includes a bounded reader for canonical
`eew.raw-capture.activation/1` registrations. It rejects unknown fields,
noncanonical or over-limit input, incomplete or reordered G01-G11 decisions,
unreviewed evidence, plaintext credentials, restricted-data or failover
substitution, format-1 or uncompressed capture, unsafe retention, insufficient
capacity, unbound metrics or redaction policy, unsafe logging, and any
scientific, warning, latency, availability, qualification, distribution, or
automation claim. Cross-field checks bind selectors to their registered
network/stations, storage identities, tombstone format, and accountable stop and
incident owners. A successful read returns a SHA-256-bound validated value; it
verifies only the registration's structure and conservative claims. It does not
prove referenced evidence, authorize a provider request, or enable a transport
path.

The public core also includes a deliberately pre-contact RT0 control-artifact
boundary. Canonical `eew.rt0-control-registration/1` records bind one validated
activation to exact evidence references, runtime and opaque storage identities,
schema/file contracts, manual-deletion rules, and conservative claims. Strict
bounded readers cover revisioned redacted results and fixed metrics,
single-use revocation, individually registered deletion attempts, create-new
deletion intents, and retention tombstones. Successor results may change only
the remaining-object count and validated lifecycle-chain heads; a failed
deletion attempt requires a new registration and can advance only through its
exact prior result and tombstone. The immutable writer uses only the registered
result and retention storage handles, creates without overwrite, reads every
artifact back, and returns redacted receipts.

The core now also exposes a bounded RT0 ordinary-log boundary. A prepared
context accepts only one validated activation/control pair and derives a fixed
run ID from a nonzero ordinal. Its emitter owns strictly increasing event
ordinals, permits only the nine fields frozen by the logging contract, maps
measure semantics and failures to closed enums, enforces activation count/size
ceilings, reserves a terminal record, and caps one run at 4 MiB. Sink failure
consumes the attempted ordinal and permanently disables retry. The `eewd`
library supplies a JSON-lines adapter that accepts only a preopened empty
regular file and maps metadata/write/flush failures to content-free categories;
it accepts and retains no path and has no network or upload interface. This is
an application emission seam, not proof that an external file is on the
registered host or deleted within 24 hours. It is not wired to a provider,
creates no activation authority, and performs no provider contact.

A separately constructible `eew.rt0-deletion-executor/1` component now owns a
narrow exact-object raw deletion capability. Before mutation it revalidates the
immediate result/revocation/deletion/intent chain, the exact intent receipt and
stored bytes, all opaque storage identities, and a bounded raw inventory with no
unknown or temporary object. It accepts only one registered content-addressed
name/hash/length at a time, re-verifies bytes immediately before removal,
observes absence afterward, stops after the first missing or failed object, and
returns only after the schema-1 tombstone is created and read back. It has no
directory, wildcard, recursive, timer, automatic cleanup, ledger mutation,
configuration selection, transport, or provider interface. Secure erasure,
Windows hard-link detection, crash durability, filesystem qualification, and
operational retention compliance are explicitly not claimed.

A separately constructible durable format-2 owner persists exact record frames
to one synchronized/read-back provisional object, verifies the released
compressed chunk and manifest, removes only the exact staging object, and reads
back a chained owner commit before returning ordered acquisition commits.
Failure preserves classifiable provisional or unreferenced-final state and
poisons the lifetime; inspection is read-only. No application or provider path
constructs this owner.

The precontact authority now also requires a ready-only reference-host token
derived from canonical `eew.rt0-reference-host-profile/1`,
`eew.rt0-reference-clock-profile/1`, and
`eew.rt0-reference-host-observation/1` artifacts. The strict readers bind
path-free host, runtime-role, four-root identity/ACL, capacity, filesystem, UTC
source, uncertainty/holdover, monotonic, and sleep/resume facts. At least two
contiguous observations are assessed deterministically; drift, inadequate
space, unsafe ACL/filesystem state, monitor loss, degraded or invalid clock,
observation gaps, and cross-domain discontinuity remain typed `no_go` evidence.
Project-authored passing fixtures prove only the component contract, not that a
real host is qualified.

The Windows-only `xtask` collector can now produce the first protected,
negative-first host observation without constructing a provider:

```text
cargo xtask rt0-reference-host probe \
  --run-id rt0-windows-host-probe-01 \
  --raw-root ABSOLUTE_EXISTING_RAW_DIRECTORY \
  --ledger-root ABSOLUTE_EXISTING_LEDGER_DIRECTORY \
  --output-root ABSOLUTE_EXISTING_OUTPUT_DIRECTORY \
  --retention-root ABSOLUTE_EXISTING_RETENTION_DIRECTORY \
  --private-output ABSOLUTE_OUTSIDE_WORKSPACE_PRIVATE_EVIDENCE.json \
  --redacted-output internal/evidence/reports/REDACTED_RESULT.json
```

It refuses a dirty source tree, repository/aliased/nested roots, replacement of
either output, unbounded subprocess output, and collection beyond a fixed
deadline. Two observations exercise exact create-new/write/sync/read-back/
remove probes and collect Windows volume, allocation, link-count, directory-
flush, ACL, runtime, resource, and local clock-service facts. Paths, SIDs, ACL
text, and raw clock output are written only to the create-new private artifact;
the internal result carries hashes and typed facts. The current collector
deliberately withholds sync/backup/authorized-reader and clock-offset claims, so
an ordinary run is expected to be `complete_no_go`. It is evidence about the
candidate host, not host qualification or activation authority.

ADR-0072's separate Windows verifier is also available, but remains unusable
without an exact path-free registration and one protected policy bundle. First
record the clean committed verifier identity:

```text
cargo xtask rt0-reference-host verifier-identity
```

The protected bundle is canonical
`eew.rt0-windows-host-verifier-private-input/1`, bounded to 1 MiB and retained
outside every repository. It contains separately hashable remediation and
rollback plans; exact four-root sync, owned-backup, and ACL policies; a local-
output-only structured clock policy; one rollback-linked external change
record; and exactly two pre-existing clock samples. Those nested hashes must
match `eew.rt0-windows-host-verification-registration/1`. Unknown fields,
noncanonical JSON, weakened source/clock bindings, incomplete plan families,
unbounded inventories, automatic mutation, and new network/provider authority
are refused.

After a separately controlled external change has produced those protected
inputs, run the read-only verifier on the exact registered clean tree:

```text
cargo xtask rt0-reference-host verify \
  --baseline-result internal/evidence/reports/BASELINE_PROBE_RESULT.json \
  --registration internal/evidence/reports/VERIFICATION_REGISTRATION.json \
  --private-input ABSOLUTE_OUTSIDE_ALL_REPOSITORIES_PRIVATE_INPUT.json \
  --private-output ABSOLUTE_OUTSIDE_ALL_REPOSITORIES_PRIVATE_EVIDENCE.json \
  --redacted-output internal/evidence/reports/REDACTED_VERIFICATION_RESULT.json
```

The verifier reads registered Cloud Files roots through
`StorageProviderSyncRootManager`, combines them with the protected non-Cloud
inventory, checks the protected owned-backup inventory, reads indexing and exact
ACL facts, performs only the registered write-capable directory-flush point
check, and consumes the two pre-existing structured-clock samples. It does not
apply ACL/indexing/sync/backup changes, start a time query, or construct/contact
a provider. The directory-flush point check does not establish crash or power-
loss durability. Paths, SIDs, ACL rules, inventories, plans, and clock samples
remain only in a create-new private evidence artifact bounded to 4 MiB. The
path-free result is revalidated by the core reader and can be only
`complete_no_go` or `complete_ready_for_reprobe`; even the latter qualifies no
host and authorizes only a fresh exact-source reference-host probe. No real
policy bundle, verification registration/result, remediation, or fresh probe is
included in the repository.

The current Package-E disposition is `no_go`. No accountable activation-bound
provider-rights approval, immutable live activation registration, actual
reference-host profile/observation campaign, host abrupt-exit or long-run drill,
named incident/operations authority, accepted stop/revocation/deletion approval,
complete sanitizer coverage, or independent security/operations review exists.
The bounded owned Windows sanitizer result covers only three registered targets;
the remaining parser targets and independent review still prevent G04. The
readers, emitter, file adapter, and synthetic component tokens are structural
safeguards only; they create no authority. An RT0 raw acquisition shadow is not
yet gate-authorized, and neither application can contact a provider through this
path.

Historical format-1 captures remain independently verifiable:

```text
cargo run -p eewctl -- --config path/to/provider-disabled-config.toml --json provider verify
```

The injected owner enforces the same finite record, byte, file, reconnect,
queue, exposure-event, and capacity limits together with ordered exposure and
tee resolution. It drains pending work before reconnect, derives reconnect
requests only from the durable cursor, terminally records rejected and duplicate
complete frames, and reserves enough ledger events to close after saturation.
The Package-C StationXML consumer tags dispatch and processing state with the
generation, converts queued or active older-generation work to explicit
unavailable outcomes, clears stale last-result state, retains immutable raw and
metadata objects, and acknowledges the barrier before acquisition continues.
Package D must still own application restart/recovery and full shutdown order.
Format 1 still never
claims complete exposure. Plaintext remains
visibly unauthenticated; configured TLS never falls back to plaintext. Captured
provider bytes retain their own terms and must not be committed or redistributed
without permission. Neither example is provider-rights evidence or campaign
authorization.

Replay always verifies every immutable manifest, envelope, and payload hash
before delivery. It orders records by the versioned UTC-plus-identity contract,
keeps original UTC and monotonic receipt clocks separate from virtual time, and
never embeds raw payload bytes in the canonical ledger. For example:

```text
cargo run -p eewctl -- --json replay run --capture-dir path/to/capture --mode accelerated --speedup 1000 --ledger-output path/to/separate-ledger.json
cargo run -p eewctl -- --json replay run --capture-dir path/to/capture --mode accelerated --speedup 1000 --fault-plan path/to/registered-fault-plan.json --ledger-output path/to/separate-fault-ledger.json
cargo run -p eewctl -- --json replay verify --capture-dir path/to/capture --ledger path/to/separate-ledger.json
```

`--mode original-time` preserves captured UTC inter-arrival offsets.
`--mode step` requires one Enter keypress per canonical replay decision.
Strict fault-plan version 1 supports registered delay, reorder, duplicate, loss,
payload-byte corruption, clock offset, stream outage, byte-range replacement,
and concurrent synthetic-record operations. The plan is capped at 1 MiB and
10,000 unique operations; duplicate expansion and total decisions also have
compiled hard limits. Each applied operation and its parameter hash is retained
in the ledger. Faulted payloads exist only in replay memory, and the immutable
captures are verified again unchanged by the test suite. Byte-range replacement
is a transport fault surrogate, not calibrated waveform clipping or saturation
detection.

Replay limits default to 10,000 records and one captured hour and are capped by
compiled hard maxima. Ledger output is atomic and no-clobber and is rejected
inside the raw capture directory. The verify command independently reopens every capture,
regenerates the complete replay without wall-time sleeping, and requires exact
canonical ledger bytes; it never prints payload bytes. A replay ledger is
deterministic input evidence, not an earthquake decision, warning, latency
benchmark, or operational qualification.

Historical archive execution is a separate evidence boundary. It accepts only
records fixed to `historical_scientific_replay`, requires their synthetic
arrival UTC to equal the decoded complete-record end, sorts equal end instants
by immutable identity, maps exact end offsets onto a fresh monotonic clock, and
performs one explicit EOF flush. Historical-session schema 1 remains readable
for waveform-only H1 playback. Schema 2 may additionally carry
`eew.historical-session.expected-stream-registry/1`, whose bounded entries
explicitly declare full FDSN identity, component group and role, exact metadata
snapshot and epoch hashes, sample rate and phase, timing basis, and required or
optional status. Existing schema-1 sessions migrate by copying their verified
file references into schema 2 and adding those values from the exact admitted
metadata plus a reviewed geometry assignment; channel suffixes and arrival
order are not role or dependency sources.

With a valid required-stream registry, the backend uses the ADR-0041 coverage
watermark and the same downstream detector-input chain as the deadline path.
It publishes value-free record, decision, barrier, frame, registry,
configuration, recordization-wait, and component-spread evidence. Missing or
invalid registry state leaves admitted raw-count viewports usable but disables
scientific detections with an explicit reason. Product creation remains at or
after coverage availability even when the retained observation or pick onset is
earlier. None of this pretends archive event time is a captured receipt, fits a
latency model, selects a detector threshold, or establishes warning capability.

One exact verified SeedLink capture can be joined to one local StationXML 1.2
snapshot through the reference CLI. The framing version and metadata retrieval
provenance are mandatory; a record ID is mandatory when the capture directory
contains more than one record:

```text
cargo run -p eewctl -- --json waveform normalize \
  --capture-dir path/to/capture \
  --record-id exact-64-digit-record-id \
  --seedlink-protocol v4 \
  --stationxml path/to/exact-snapshot.xml \
  --metadata-provider-id exact-provider \
  --metadata-endpoint-id exact-endpoint \
  --metadata-session-id exact-retrieval-session \
  --metadata-retrieved-utc-nanos 1786672800000000000 \
  --metadata-source-url https://example.invalid/fdsnws/station/1/query
```

The command re-verifies the immutable capture before parser trust, reads the
metadata file under the StationXML admission bound, and requires one canonical
source/complete-record-interval epoch match. Missing, ambiguous, crossing, or
sample-rate-mismatched metadata fails closed. The admitted miniSEED record
retains the exact digital samples, parser identity, timing quality, and payload
hash. A separate SI acceleration, velocity, or displacement series is produced
only when the admitted sensitivity and unit chain support it; otherwise the
result retains a structured non-physical reason. This scalar sensitivity
division is explicitly not response removal. Complete, sensitivity-only, and
unsupported response states remain distinct. When a response exists, its
validated stages are retained in numeric order under a project-owned schema
with exact snapshot hash, decoded-response hash, parser identity, normalized
units, stage-local hashes, gains, transfer parameters, and decimation fields.
CLI output exposes only fixed-size stage-family counts and lineage hashes; it
never emits response coefficients, raw samples, or converted sample values.

The offline research package also registers a value-free FDSN StationXML 1.2
XSD conformance reference for the production semantic admission boundary. The
official schema is not redistributed because no upstream redistribution
license was observed. Supply a local byte-exact copy of release `v1.2` with
SHA-256
`5d5ce5e6fd26510f87a15bce194894bfaacd3e38a8d04ee26123e8a07da56096`:

```text
cd research/eew-reference
uv run --offline --locked --all-extras eew-stationxml-xsd-reference \
  --schema path/to/fdsn-station-1.2.xsd \
  --fixture-root ../../tests/fixtures/stationxml-xsd-reference/v1 \
  --output path/to/new-reference.json
```

The command checks the caller-supplied schema identity before opening the
bounded project-authored fixtures, disables network and entity resolution, and
creates its result without replacing an existing file. Its locked lxml/libxml2
validator is an offline test reference, not a production dependency or runtime
fallback. The committed oracle establishes only synthetic grammar/semantic
boundary evidence; it says nothing about provider metadata correctness,
calibration, live retrieval, latency, scientific performance, warning
capability, or operational qualification.

`eew-core` also provides the live metadata ownership and bounded retrieval
composition seams. The ownership boundary stages an already admitted StationXML candidate, atomically activates one
immutable content hash, pins that exact snapshot to a record before
normalization, confirms identical bytes without changing the content version,
and refuses new pins at the configured monotonic stale cutoff. Invalid refresh
observations retain the active version; rollback requires an exact retained
hash and expected active version and creates a new forward version. State,
transition, and pin summaries contain fixed-size lineage and explicit claim
limits. A separate network-free filesystem boundary now stores exact raw
StationXML bytes under their content hash, a strict canonical provenance
manifest for the first stored admission, and create-only per-process transition
records with contiguous ordinals, previous-record hashes, and active-version
and content continuity. Every
read is bounded and re-admits the original bytes; whole-store verification
rejects tampering, unknown or temporary entries, orphan objects, broken chains,
and successful transitions whose snapshot is absent. A retrieval controller
now builds a fresh absolute-deadline request for each due attempt, binds exact
provider/endpoint/URL/source-set identity, requires HTTP 200 FDSN StationXML as
`application/xml` with identity content coding, revalidates one-shot TLS/HTTP
evidence, strictly admits the bounded body, and stores a redacted schema-2
attempt beside its transition. Status, redirect/authentication/cookie/upgrade,
media, encoding, body-bound, parser, registry-selection, and storage failures
are typed. ETags are retained only as hashed opaque header evidence and never
used as content identity. The controller proposes changes on a cloned registry,
persists exact content and the transition record, and exposes the new state only
after read-back; a failed transition write therefore cannot activate metadata
in memory. The configured refresh interval is enforced before transport and no
polling interval is selected by the implementation.

Stored history never
restores live freshness after restart; later identical-content confirmations
retain their new retrieval provenance in transitions without rewriting that
manifest. All current retrieval tests use injected local fixtures and contact no
provider. Provider-specific authorization/terms/rate configuration, actual live
retrieval evidence, and `eewd` live-path integration remain unimplemented, so no
provider, station inventory, operational metadata, latency, or warning claim
follows.

All verified captures in one bounded directory can then be normalized and
assembled through the reference CLI:

```text
cargo run -p eewctl -- --json waveform assemble \
  --capture-dir path/to/capture \
  --seedlink-protocol v4 \
  --stationxml path/to/exact-snapshot.xml \
  --metadata-provider-id exact-provider \
  --metadata-endpoint-id exact-endpoint \
  --metadata-session-id exact-retrieval-session \
  --metadata-retrieved-utc-nanos 1786672800000000000 \
  --metadata-source-url https://example.invalid/fdsnws/station/1/query \
  --reorder-window-millis 250 \
  --max-records 10000 \
  --max-span-seconds 3600 \
  --max-pending-records 4096 \
  --max-pending-windows 4096 \
  --max-windows-per-record 64 \
  --filter-high-pass-hz 0.5 \
  --filter-low-pass-hz 20 \
  --filter-warmup-millis 1000 \
  --correct-response \
  --resample-hz 50 \
  --orient-zne \
  --component-coherence \
  --aggregate-health
```

The command sorts independently verified captures by exact arrival UTC,
defines a versioned virtual processing clock as the offset from the first
arrival, normalizes every record fail-closed, and waits no longer than the
configured component deadline. It groups only an exact waveform provider,
endpoint, network, station, location, two-character channel family, and
StationXML snapshot identity. Every component retains its full source, epoch,
response, unit, sample, capture, session, and retrieval provenance.

Outputs explicitly distinguish accepted, duplicate, and late inputs; first,
contiguous, gap, overlap, metadata-change, sample-rate-change, and
session-change continuity; complete or incomplete component sets; vertical,
horizontal, oblique, and non-orthogonal geometry; and eligible, degraded, or
ineligible windows with structured reasons. Missing components never block an
unrelated station. Pending records, tracked groups/streams, recent duplicate
IDs, retained windows, per-record window fan-out, input count, and capture span
are bounded.

One-second windows use a timing basis selected from the complete pending
evidence, independent of network arrival order: one causally first vote per
channel selects the modal exact rate, then the finest timestamp representation
and deterministic evidence tie-breakers select the phase. Every slice retains
its encoded phase, precision basis, raw signed residual, allowance, and
alignment verdict. Finalization is keyed by the window ordinal, so a later
record cannot reopen the same second merely by encoding a slightly different
phase. Residuals within representational precision remain usable; residuals
outside it, or ambiguous at half a sample period, make continuous materialization
unavailable without discarding the source records.

Every record boundary inside a channel window separately reports sample,
metadata epoch/snapshot, response, sample-rate, transport-session, and encoding
continuity. A reset of any processing basis prevents digital or physical slices
from being treated as one continuous run. Waveform health and correction return
typed unavailable results and clear prior causal state; they do not turn this
data condition into a pipeline-poisoning structural error. Snapshot changes are
also isolated by the component-group key and cannot be silently mixed.

Assembly output schema version 9 also applies bounded causal digital-health
checks without changing the retained records. For miniSEED 2 it exposes the
datalogger's amplifier-saturation, digitizer-clipping, spike, and questionable-
time flags; miniSEED 3 reports those legacy flags as unavailable. Integer
encodings are checked for exact representable-rail contact and repeated rail
runs. Floating encodings have no inferred finite rail and remain explicitly
unavailable for that check.

Exact-value stuck runs carry only across contiguous records. A trailing,
prior-sample MAD check emits short spike candidates and confirms them after
recovery, including across record boundaries. A bounded prior-record baseline
compares per-record digital sample standard deviation after explicit clean-
exposure warmup and reports
nominal, elevated, quiet, warmup, or unavailable. Gap, overlap, metadata,
sample-rate, transport-session, encoding, or explicit analyzer resets discard
causal history visibly. Per-channel detection and amplitude recommendations are
`no_restriction`, `downweight`, or `exclude`; the reasons remain separate.

These are classifiable digital diagnostics, not proof that a sensor is healthy.
Encoding-rail contact does not reveal an undocumented lower instrument rail,
the causal spike check is not the noncausal daily MUSTANG metric, and the noise
baseline is neither response-corrected nor a regional noise model. Scalar
sensitivity is still not response removal.

The three filter arguments are optional as a group and have no silent defaults:
supplying any one requires all three. When selected, the production core applies
one second-order Butterworth high-pass section followed by one second-order
Butterworth low-pass section using direct-form II transposed state and zero
lookahead. Cutoffs, per-sample-rate coefficients, a versioned method identity,
the sensitivity/epoch/response basis, and a caller-selected post-reset warmup
are retained. Filter state crosses only supported contiguous records; gaps,
overlaps, metadata or sample-rate changes, transport-session changes,
unavailable physical input, unsupported Nyquist geometry, and explicit reset
discard state visibly. Output phase is frequency-dependent; no constant group
delay is claimed.

The committed project-authored synthetic differential fixture compares the
100 Hz, 0.5-20 Hz design, streaming state, 64 output samples, and selected
frequency responses with SciPy 1.18.0 and NumPy 2.5.2. Those tools are offline
references, not runtime dependencies or fallbacks. The maximum observed
absolute differences for the committed fixture are 2.23e-16 for coefficients,
9.33e-15 for output samples, 9.77e-15 for state, 1.20e-13 for response
magnitude, and 3.16e-14 radians for phase. This is synthetic/component evidence
only, not passband suitability, calibrated response correction, or scientific
accuracy.

`--correct-response` is optional and requires all three filter arguments. It
does not replace the original counts, scalar-sensitivity values, or passband-
only values. The legacy registered sensor subset accepts exactly one non-flat
continuous-time `LAPLACE (RADIANS/SECOND)` pole-zero stage with two exact origin
zeros and either two stable real poles or one stable conjugate pair. The bounded
full-response subset additionally accepts the registered `0/4`, `2/4`, and
`4/6` analog root families. Poles must be strictly left-half-plane; zeros must
be at the origin or strictly left-half-plane; complex roots require an
unambiguous conjugate partner. Additional stages must have explicit positive
gains and a supported bounded digital family. Nonempty coefficient stages are
evaluated only when they declare the `DIGITAL` transfer-function family; analog
coefficient conventions and digital pole-zero stages remain unsupported. FIR
stages expand StationXML `ODD` and `EVEN` symmetry before evaluation. Every
stage must have a complete contiguous unit chain, and the sensitivity frequency
must lie inside the configured band and below Nyquist. Shaped-stage,
missing-gain, invalid-root, improper-cardinality, numeric, rate-composition,
resource-bound, no-candidate, and unsupported-passband cases produce typed
unavailable reasons; none silently falls back while claiming response removal.

Supported digital coefficient and FIR chains are always measured by the
versioned ADR-0035 profile. The legacy narrow correction requires that chain to
pass unchanged pass-through limits. The bounded full-response path instead
retains that verdict and directly includes the supported chain in its fitted and
validated complete-response transfer. The cumulative profile uses 16,385 band
points and a nested 4,097-point grid, reports sampled extrema and the observed
resolution delta, and validates each stage's delay separately. The
`digital_chain_report` and `bounded_response_design_report` examples require an
exact canonical source, observation time, sample rate, band, and caller-supplied
StationXML. Their JSON binds results to one covering epoch and retains snapshot,
epoch, response, and derived-coefficient hashes without embedding provider
payloads in source.

For every supported subset, scalar sensitivity anchors absolute amplitude. The
legacy path algebraically cancels two origin zeros inside the configured
second-order high-pass and emits two stable causal SOS sections. The full path
builds a stable rational initializer for a fourth-order Butterworth high-pass
and fourth-order Butterworth low-pass target, then selects the first passing
real causal FIR from the frozen 9/17/33/65-tap and ridge registry. Selection and
validation directly evaluate the admitted analog-plus-digital response on
4,097- and 16,385-point nested grids; they bound sampled amplitude error, delay
error/spread, FIR gain/L1, resolution change, and a 262,144-sample impulse tail.
The full path adds seven samples of explicit equalization delay and at least 30
seconds of post-reset invalid startup. Both paths have zero lookahead, visible
zero-state resets, frequency-dependent phase, and no generic evalresp or
noncausal FFT-deconvolution claim.

Committed independent correction fixtures use SciPy 1.18.0 and NumPy 2.5.2.
Version 1 checks the legacy SOS coefficients, split state, mixed edge-case
samples, and selected responses. Version 2 independently checks full-response
candidate selection, residual taps, transfer response, dense metrics, transient
guards, and split SOS-plus-FIR output on a project-authored synthetic `4/6`
response. Python is an offline reference only, never a runtime dependency or
fallback. This is registered synthetic/component evidence, not representative
natural-record validation, passband suitability, scientific accuracy, or
public-candidate qualification.

The ADR-0050 public contract audit follows the terminal EXP-0010 numerical
failure without opening provider data or changing its frozen limits. Its
project-authored fixture covers every registered bounded-full `0/4`, `2/4`, and
`4/6` root family; impulse, sinusoid, and deterministic broadband inputs;
transport-boundary state preservation; gap/overlap resets; warm-up and
resampling validity edges; and oblique canonical orientation. An independent
SciPy oracle is bound to the actual Rust cascade, residual FIR, 100-to-50 Hz
decimator, and orientation transform. Passband controls agree, while a 0.3 Hz
transition signal fails the frozen waveform limits only when the finalized
reference applies its additional permanent 0.25/0.4/22/25 Hz spectral taper.
Removing that extra taper makes every family pass with normalized RMSE below
0.00035. This is a value-independent contract counterexample, not proof that
either implementation is physically authoritative, an explanation of any
private value, a Gate-A pass, or operational evidence.

ADR-0051 therefore registers EXP-0011 as a distinct finalized offline oracle,
without changing production or reopening any prior result. The oracle composes
the independently evaluated complete ObsPy response, the fourth-order
0.5-20 Hz Butterworth target, and the declared residual delay into one bounded
frequency-domain transfer on the first even default SciPy next-fast grid at or
above twice the segment length. One exact NumPy `rfftfreq` array is passed
unchanged to ObsPy's direct-frequency evalresp API and the independent target.
It never materializes an unconstrained inverse and uses no water level,
response prefilter, mean removal, time taper, production coefficient, or
production value. The unchanged causal 65-tap anti-alias stage follows the
finalized transform; raw-record/sample identity, segment state, response grids,
natural limits, and review rules remain those of EXP-0010.

The even-length rule is an additive, public-reproducible correction. At 257
samples the default next-fast length is odd 525; ObsPy evalresp includes 50 Hz,
while NumPy's odd RFFT grid ends at 49.904761904761905 Hz. The corrected rule
selects even length 528 so response, target, and waveform spectra have one exact
grid and a real Nyquist bin. The original v1 fixture remains reproducible; v2
binds the correction and all prior readers remain available.

Even length did not by itself make the two separately constructed float arrays
byte-identical: ObsPy uses `linspace`, while NumPy's RFFT uses `rfftfreq`. A
public scan found different rounding for 344 of 1,197 even fast lengths, first
at native length 7 and `nfft=14`. The second additive correction supplies the
one NumPy array directly to evalresp; it introduces no tolerance,
interpolation, relabeling, threshold, corpus, or production change. Fixture v3
binds this exact-frequency contract while v1 and v2 remain reproducible.

The public EXP-0011 audit exercises the actual new Python processor across all
three registered root families and six project-authored signal classes. All
eighteen bounded-target comparisons pass the frozen waveform limits with
normalized RMSE below 0.00050. The old-prefilter low-transition controls remain
failed near 0.135, and deliberate response-gain and target-gain mutations fail
for every family and signal. A Rust test binds the shared production hashes to
the prior cross-language vectors. This remains synthetic/component evidence,
not a provider-data Gate-A result, physical-authority decision, detector result,
latency result, warning claim, or production dependency.

`--resample-hz` is optional and requires `--correct-response`; response
correction in turn requires the complete explicit passband configuration.
There is no resampling default. The first boundary accepts only corrected,
response-removed physical values at a finite positive integer-Hz input rate
with a whole-nanosecond period. The target must also have a whole-nanosecond
period, cannot exceed the input rate, and must divide it exactly. The default
runtime bound permits decimation factors through 16; upsampling and fractional
ratios remain typed unavailable states.

An identity-rate request is a bit-exact copy with zero delay. For decimation,
the core applies a zero-lookahead odd-length symmetric Hamming-window FIR with
`2 * 16 * factor + 1` taps, unity DC gain, and cutoff at 80 percent of the
target Nyquist frequency. It reports a linear-phase signal group delay of 16
target samples. Output samples select semantic input indices
`0, factor, 2 * factor, ...` in each one-second component window. The target
grid therefore preserves the selected station-local instrument phase and its
timing precision instead of claiming Unix-epoch-zero alignment. Timestamps are
causal computation times and are not shifted backward to hide the reported
filter delay. Sample-level cross-station grid alignment is not provided by
this boundary.

Filter history crosses only semantic windows with exact corrected-basis,
design, and upstream sample continuity. A precision-bounded reported-phase
change remains visible without independently resetting valid sample state.
Upstream correction resets, skipped or repeated windows, gaps, basis changes,
unsupported rates or grids, unavailable correction, and explicit reset clear
history visibly. Original digital, scalar-sensitivity, and corrected values
remain separately retained; an unavailable resampling channel never falls
back to any of them while claiming a resampled product. Input/output samples,
tracked streams, decimation factor, and FIR tap count all have compiled bounds.

The project-authored causal-resampling v2 fixture uses pinned SciPy 1.18.0 and
NumPy 2.5.2 to compare a 65-tap 100-to-50 Hz design, split streaming state,
257 mixed tone/impulse/step samples, semantic-index selection at five
registered phases, post-history validity, and selected magnitude/phase
responses. The version-1 Unix-zero fixture remains immutable historical
evidence, and phase-zero v2 value bits are checked against it. The Python
implementation is an offline reference only, never a runtime dependency or
fallback. This is synthetic/component evidence, not representative waveform
validation, passband suitability, scientific accuracy, or public-candidate
qualification.

`--orient-zne` is optional and requires `--resample-hz`. The transform accepts
only exactly three supported resampled components with compatible snapshot,
unit, correction configuration, resampling design, target rate, station-local
phase/timing basis, UTC start/end, sample count, response-removal state, and
validity. It retains channel labels
for provenance but never uses their suffixes to determine direction or to
supply a fallback.

The canonical output order is `Z(up), N, E`. For StationXML azimuth clockwise
from true north and dip positive down, each sensor row is
`[-sin(dip), cos(dip)*cos(azimuth), cos(dip)*sin(azimuth)]`. A closed-form
3-by-3 inverse is admitted only when the absolute determinant is at least 0.1
and the infinity-norm condition number is at most 10. The normalized
reconstruction residual is bounded at `1e-12`; row-order handedness, matrix,
inverse, determinant, condition number, geometry hash, output-axis signs, and
the exact input epoch/response/resampling/value hashes are retained.

Validity is the maximum of the three valid-from indices only when all three
inputs become valid. Input resets remain visible, but the pointwise transform
has no cross-window state and no lookahead. Missing or duplicate components,
unavailable resampling, incompatible units/grids/bases, singular or ill-
conditioned geometry, non-finite arithmetic, and capacity failures never emit
an unrotated series while claiming canonical axes.

The admitted model does not yet retain StationXML's optional azimuth/dip
measurement-error attributes. Every orientation product therefore reports
that measurement uncertainty as unavailable rather than treating it as zero.
Registered project-authored analytical and end-to-end synthetic cases cover
identity, horizontal rotation, an oblique triad, permutation/sign, impulse and
vector norm, near-singular rejection, asymmetric validity intersection,
timestamps, overload rollback/recovery, repeatability, and value-free output.
This is component evidence, not surveyed installation accuracy, representative
waveform validation, scientific accuracy, or operational qualification.

`--component-coherence` is optional and requires `--orient-zne`. It accepts
only an available canonical Z(up)/N/E product and uses zero lookahead. The
bounded default retains up to 256 trailing valid vectors and requires at least
32 before reporting the three centered zero-lag correlation coefficients for
Z-N, Z-E, and N-E. Its two-pass scale-normalized arithmetic avoids a physical-
unit amplitude threshold; a numerically constant axis remains a typed
unavailable result rather than a fabricated coefficient.

State crosses windows only under exact canonical basis, grid, and time
continuity. A gap, basis change, upstream reset, unavailable canonical input,
or explicit reset discards retained vectors visibly; bounded group or input
capacity errors leave prior state unchanged so a later valid input can recover.
The product retains exact contributing segment and basis hashes without
serializing canonical sample values.

The public [EarthScope MUSTANG `cross_talk` description](https://service.earthscope.org/mustang/metrics/docs/1/desc/cross_talk/)
is a conceptual reference for inspecting zero-lag channel correlation, not a
claim of metric equivalence. MUSTANG's documented calculation uses selected
earthquake windows; this implementation uses a caller-owned causal rolling
window and does not calculate spectral coherence. No registered natural-record
threshold, calibrated health classification, or numeric station weight exists,
so the only emitted recommendation is observation-only with no automatic
weight change. The committed analytical and end-to-end cases are class-5
synthetic/fault-injection evidence, not representative waveform validation or
an operational station-quality decision.

`--aggregate-health` is optional and requires `--component-coherence`. It
builds a deterministic registry from the exact station-instrument paths
observed in that bounded CLI run, retains one latest value-free health and
correlation observation per path, and emits one final clock-tick snapshot.
Every registered path is explicitly `current`, `stale`, or `never_observed`;
the default freshness interval is 30 seconds of the versioned monotonic
processing clock and is an engineering reference bound, not a provider SLO.
Clock-only ticks make age transitions visible even when no new waveform
arrives. Clock regression, lineage mismatch, unregistered input, and capacity
errors fail atomically.

The exact observation path preserves waveform provider and endpoint, FDSN
network, station, location, two-character channel family, and metadata
provider and endpoint. Aggregation by network/station is a reporting hierarchy,
never a replacement stream identity. This follows the
[FDSN source-identifier hierarchy](https://docs.fdsn.org/projects/source-identifiers/en/latest/definition.html);
the [FDSN location-code guidance](https://docs.fdsn.org/projects/source-identifiers/en/v1.0/location-codes.html)
also makes clear that a location groups channels but need not identify one
physical instrument.

Dependency summaries are derived only from exact FDSN network, waveform
provider/endpoint, and metadata provider/endpoint identities. The core API can
add bounded caller-declared transport-path, clock, power, cable, landing, or
interrogator identities, but this observed-input CLI mode declares none. It
never infers a dependency from waveform similarity or correlation. A summary
can report that two or more distinct registered network/station identities
currently have existing degraded or ineligible observations under the same
explicit dependency. It cannot attribute a cause, prove infrastructure
independence, change an existing categorical recommendation, or emit a numeric
station weight. Missing and stale exposure remain in every station and
dependency denominator.

CLI output retains filtered and corrected values only inside separate in-
availability, warmup, and aggregate statistics, never raw, scalar, filtered, or
corrected, resampled, or canonical sample values. Passband-only summaries remain
`response_removed: false`; supported correction summaries alone say
`response_removed: true`; resampling preserves that assertion only for a
supported corrected input, and canonical orientation preserves it only for a
complete compatible resampled triad. Coherence summaries likewise omit canonical
sample values. Calibrated station weights, detection, and warning capability do
not yet exist.

After installing `cargo-nextest`, `cargo-deny`, `typos-cli`, `taplo-cli`,
`actionlint`, CPython 3.14.7, and uv 0.11.17, populate the exact Python reference
environment once while network access is available:

```text
cd research/eew-reference
uv sync --locked --all-extras
cd ../..
```

Then run the complete stable local gate. Its Python phase is locked and
network-free:

```text
cargo xtask ci
```

That self-contained phase runs 251 Python tests with zero skips. The separate
caller-supplied FDSN StationXML 1.2 XSD test remains an explicit local gate;
set `EEW_FDSN_STATIONXML_1_2_XSD` to the exact XSD's absolute path and run
`uv run --offline --locked --all-extras pytest` from
`research/eew-reference` to execute all 252 tests.

Query the canonical software-completion contract with:

```text
cargo xtask completion-status --json
```

The command reports every implemented, partial, unimplemented, externally
blocked, superseded, and invalid/stale matrix row. It exits nonzero until all
required software rows are implemented; operational qualification remains a
separate prospective and independent-review gate.

Verify the canonical active-policy versus compiled-hard-maximum dispositions
with:

```text
cargo xtask parser-limit-dispositions
```

The command strictly parses and canonically reproduces
`config/parser-limit-dispositions-v1.json`, compares it with repository-policy,
sanitizer-harness, and library hard-maximum constants, and verifies that the
selected map assets fit their active policies. `cargo xtask check` and
`cargo xtask ci` run the same invariant automatically. Current repository paths
select 16 MiB for StationXML application documents, 16 KiB for the pinned
offline source inventory, and 2 MiB for bundled-package build verification and
the matching sanitizer harness. The console runtime is tighter at the exact
417,285-byte compiled package. The separately compiled 64 MiB, 128 KiB, and
16 MiB maxima are dormant, were not run by those active-policy sanitizer
campaigns, and inherit no verdict. Selecting one first requires a registered
policy change, matching harness/runner/documentation updates, an exact-source
campaign and complete local gate, and a recorded named independent security
review.

Inspect the canonical independent parser-security review scope with:

```text
cargo xtask parser-security-review-scope
```

The strict `config/parser-security-review-scope-v1.json` inventory binds all 16
registered cargo-fuzz targets to their public byte-entry sources, selected
campaign ceilings, production-limit sources, reviewed corpus identities, pinned
hosted and clean-tree Windows execution policy, and the separate dormant-limit
registry. `cargo xtask check` and `cargo xtask ci` verify the same inventory,
including exact target parity across `fuzz/Cargo.toml`, the hosted matrix, and
the Windows runner. Its `inventory_text` and `http_response` entries bind the
five selected audit callers to `parse_channel_text` or `parse_response_bytes`:
the France documentation audit, France FDSN metadata audit, two-region fixture,
two-region live-v2 audit, and its successor. They share one compiled limit
source and exercise both the 2 MiB standard and 8 MiB large profiles. Six compact cases cover the two
inventory response ceilings, the shared 64 KiB and 64-field HTTP header
ceilings, and both HTTP body ceilings at maximum plus one without storing large
bodies in the repository. Exact maximum tests pass size admission. Inventory
row-count semantics remain bounded but have no exact boundary verdict. The
scope is review input only: an internal commissioning record must
still bind an exact commit/tree and campaign-report hashes, name both a triage
owner and an independent reviewer, retain findings and negative results, and
record the actual verdict. The command does not close SEC-001 or authorize
production ingestion.

Verify a separately downloaded copy of the six files named by
`assets/map-context/natural-earth-v5.1.2/source-inventory.json` with:

```text
cargo xtask map-context verify-natural-earth --source-dir <directory>
```

The verifier performs no download. It refuses missing, path-escaped, size-
mismatched, hash-mismatched, or wrong-snapshot inputs and prints a
path-free receipt for the exact framed source snapshot.

Rebuild the derived package into an existing empty output directory with:

```text
cargo xtask map-context build-natural-earth --source-dir <directory> --output-dir <directory>
```

Generation accepts only the six verified inputs, performs no download or
fallback, refuses existing outputs and unsupported geometry or retained values,
quantizes longitude/latitude to nearest signed microdegrees (halves away from
zero), preserves source feature/part/ring order, and compares two independent
in-memory builds before writing. The committed package has SHA-256
`245164375c795425ec7e439a6377e85f44bba9a7e8deca3b7b6f422fbb2c6bc7`:
859 features, 14,087 coordinate tuples, 243 label candidates, and exact resource
ceilings equal to the decoded work.

Verify the committed recipe, style, manifest, package bytes, counts, and bounds
without the source checkout or network access with:

```text
cargo xtask map-context verify-bundled-natural-earth
```

The underlying Rust checks are:

```text
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo check --manifest-path fuzz/Cargo.toml --all-targets --locked
cargo clippy --manifest-path fuzz/Cargo.toml --all-targets --locked -- -D warnings
cargo nextest run --workspace --all-features --profile ci
cargo test --workspace --doc
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny check
cargo deny --manifest-path fuzz/Cargo.toml check
cargo xtask parser-limit-dispositions
cargo xtask miniseed-differential verify
cargo xtask miniseed-differential verify-v2
cargo xtask miniseed-differential verify-qualification
cargo xtask fuzz smoke
```

Default tests are deterministic, use no external network service, and do not
contain provider-derived waveform data or credentials.

Before decoded samples can enter scientific processing, the stable gate also
regenerates and verifies two immutable project-authored miniSEED corpus
revisions and the current public-profile qualification:

```text
cargo xtask miniseed-differential verify
cargo xtask miniseed-differential verify-v2
cargo xtask miniseed-differential verify-qualification
```

The preserved v1 corpus has 23 cases covering miniSEED 2 and 3 across INT16,
INT32, FLOAT32, FLOAT64, Steim-1, and Steim-2, plus registered timing, framing,
CRC, blockette, SID, JSON-header, sample-capacity, and non-finite boundaries.
The v2 corpus retains those bytes and adds seven EXP-0016 records spanning all
six preregistered observed-header signatures, the 4/692 sample-count endpoints,
the 200-sample multi-frame baseline, timing qualities 80/90/100, and populated
frame counts 1/2/3/5/6/7. The nonzero Blockette 1001 reserved octet is retained
only as an exact opaque legacy compatibility byte; it is not assigned FDSN
semantics or claimed as conformant.

Both revisions compare project admission with hash-bound observations from
official EarthScope libmseed 3.5.4 at commit
`d6e6ad306de5b7bdde072e5a5e3d58ddcc11abd8`. EXP-0016 additionally requires
exact samples and timing from locked ObsPy 1.5.0 and passes 13 registered
fault-injection classes. The default gate is deterministic and network-free,
does not execute C code, and reads no provider or private waveform data. This
is public synthetic/fault-injection evidence only; it does not establish
natural-waveform suitability, DSP Gate A/C1, warning capability, or operational
qualification.

libmseed is an Apache-2.0 external differential reference only. It is not
vendored, linked into a production component, or used as a silent fallback.
To repeat the live check, build and test that exact external checkout using its
upstream procedure, compile `tools/libmseed-reference/oracle.c` against the
resulting static library with compiler warnings treated as errors, and run:

```text
cargo xtask miniseed-differential verify --oracle path/to/libmseed-oracle --libmseed-source path/to/libmseed-v3.5.4
cargo xtask miniseed-differential verify-v2 --oracle path/to/libmseed-oracle --libmseed-source path/to/libmseed-v3.5.4
```

The registered Windows x64/MSVC reference run found 13 exact common-field and
sample agreements, three mutual rejections, six explicit project-stricter
rejections, and one isolated reference-process crash. The crash occurred when
a 512-byte miniSEED 2 record declared a 1024-byte record length; project
preflight rejected it before decoder entry. This is registered
synthetic/fault-injection evidence for that exact build, not a claim about all
libmseed builds or provider data. The v2 extension retained those outcomes and
added seven exact libmseed agreements, for 20 equivalent accepts across its 30
cases.

The optional sanitizer targets require cargo-fuzz 0.13.2, the pinned
`nightly-2026-08-11` toolchain, and an AddressSanitizer-capable host:

```text
cargo +nightly-2026-08-11 fuzz run configuration -- -runs=100000 -max_len=65537 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run provider_audit -- -runs=100000 -max_len=524292 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run inventory_text -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run http_response -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_envelope -- -runs=100000 -max_len=16842775 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_manifest -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_run_ledger -- -runs=100000 -max_len=66048 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run acquisition_exposure -- -runs=100000 -max_len=66048 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run stationxml -- -runs=100000 -max_len=16777217 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run context_manifest -- -runs=100000 -max_len=65537 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run context_source_inventory -- -runs=100000 -max_len=16385 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run context_package -- -runs=100000 -max_len=2097153 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run raw_capture_activation -- -runs=100000 -max_len=262656 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_v2 -- -runs=100000 -max_len=524288 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run rt0_control -- -runs=100000 -max_len=262146 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run rt0_windows_host_verifier -- -runs=100000 -max_len=1048577 -timeout=5 -rss_limit_mb=1024
```

These exercise only the strict application-configuration reader, bounded audit
framing/INFO parser, FDSN channel-text metadata parser, narrow HTTP/1.1 response
framing parser, format-1 capture envelope/manifest readers, version-dispatching
capture-run-ledger object reader, strict acquisition-exposure object reader,
exact StationXML admission boundary, bounded context manifest/source-inventory/
quantized-package readers, raw-activation reader, compressed format-2 readers,
and RT0 control/reference-host/remediation/ordinary-log readers, plus the
protected Windows-verifier private-input reader. They do not connect to a
provider or authorize production ingestion. Live provider tests are separate,
explicit
operator actions; the deterministic default suite uses only local mock sessions
and synthetic waveforms.

The configuration sanitizer ceiling is 65,537 bytes: one byte beyond the strict
64-KiB application-configuration limit so the same target can exercise both the
exact maximum and the pre-deserialization overbound refusal.

The format-1 capture-envelope sanitizer ceiling is 16,842,775 bytes: the
22-byte fixed prefix, 64-KiB header maximum, 16-MiB payload maximum, and one
refusal byte. An exact-only compact seed constructs a complete 16-MiB-plus-one
declared-payload input through fallible allocation, while the reviewed compact
header seed independently reaches the 64-KiB-plus-one header refusal. The
format-1 manifest target retains its 262,144-byte harness ceiling; its compact
seed reaches the production 64-KiB manifest maximum plus one, and the separate
envelope target owns the referenced chunk decoder's payload boundary.

The capture-run-ledger and acquisition-exposure sanitizer ceilings are 66,048
bytes, matching their bounded harness limits: the strict 64-KiB production
object ceiling plus 512 bytes of filename/directive framing. Their compact
repeat seeds deterministically expand to a 65,537-byte object and exercise the
production maximum-plus-one refusal without storing an overbound corpus file.

The StationXML sanitizer ceiling is 16,777,217 bytes: one byte beyond the
16-MiB `StationXmlLimits::default()` document ceiling used by the target and
production application paths. An exact-only compact repeat seed expands to that
maximum-plus-one input without storing a 16-MiB corpus file. This campaign does
not claim coverage of the separately configurable 64-MiB compiled hard maximum.

The context-manifest sanitizer ceiling is 65,537 bytes: one byte beyond the
64-KiB bundled-build and crate hard ceiling. The context-source-inventory
ceiling is 16,385 bytes: one byte beyond the pinned Natural Earth inventory
policy; it does not claim the separately configurable 128-KiB crate hard
maximum. The context-package ceiling is 2,097,153 bytes: one byte beyond the
bundled package policy used by the target; it does not claim the separately
configurable 16-MiB quantized-package hard maximum. Exact-only compact repeat
seeds reach each overbound refusal without storing large corpus files.

The Windows-verifier sanitizer ceiling is 1,048,577 bytes: one byte beyond the
strict 1-MiB private-input limit so the same target can exercise both the exact
maximum and the pre-deserialization overbound refusal.

On x64 Windows with Visual Studio C++ Build Tools and its AddressSanitizer
component, the bounded parser campaigns can be run without changing the reviewed
corpora or the system `PATH`:

```text
pwsh -NoProfile -File .\tools\run-windows-rt0-sanitizers.ps1
```

The documented command uses PowerShell 7; Windows PowerShell may be substituted
when its existing execution policy permits local scripts. The runner does not
change that policy. It requires a clean committed tree, the pinned nightly and
cargo-fuzz versions above, and an installed
`clang_rt.asan_dynamic-x86_64.dll`. It discovers that runtime through `vswhere`,
prepends it only to the runner process environment, copies the reviewed seeds
under ignored `target/`, and removes the generated campaign corpora after each
target. `-Target` selects a subset and `-Runs` changes the bounded execution
count; evidence reports must record any nondefault value.

## License, contributions, and publication state

Project-authored material in this repository, including source code, build and
test tooling, documentation, and synthetic fixtures, is licensed under the
[GNU General Public License v3.0 only](LICENSE), expressed as
`GPL-3.0-only`. Third-party dependencies retain their own licenses. The root
`NOTICE` records the current scope and exclusions; in particular, the project
license grants no rights to provider data, external reference material,
standards text, models, weights, datasets, coefficients, or separately licensed
files.

Contributions are accepted under `GPL-3.0-only`. A contributor must have the
right to submit the work and must disclose incorporated third-party material;
no contributor license agreement is currently used.

Cargo packages remain non-publishable while the reviewed public-source export,
complete dependency notices/SBOM, provider-rights decisions, and release legal
review are unfinished. Selecting a source-code license does not authorize a
public alert service, provider-data redistribution, or any scientific or
operational claim. Provider capture additionally requires the explicit local
retention controls described above.
