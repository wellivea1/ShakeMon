# Experimental EEW Groundwork

A Rust foundation for an experimental earthquake early warning platform. The
current application supports bounded development acquisition, verified historical waveform playback,
development association/location from external phase references, and engineering
tests of station detection and picking. It does not issue earthquake
warnings and is not qualified for safety decisions. Use official native alerts
as the primary source where available.

The authorized release stage remains R0 research groundwork. Development
transport debugging does not qualify a live scientific service. Detector thresholds
are unselected. Association, source location, magnitude, ground motion/intensity,
scientific alert decisions, public distribution, and protective automation are
not yet implemented as an authoritative end-to-end system.

## What works

- Bounded SeedLink 3/4 framing, miniSEED 2/3 admission, and StationXML channel
  epochs with source, time, unit, and response provenance.
- Immutable capture, integrity verification, and deterministic original-time,
  accelerated, and stepped replay.
- Causal component assembly, station health, filtering, supported response
  correction, integer resampling, orientation, and detector-input frames.
- Candidate detectors, AIC onset refinement, and explicit P/S assessment with
  unselected thresholds. A distinct qualified count-domain vertical frame also
  reaches an unselected recursive STA/LTA adapter.
Physical station processing consumes only the intersected canonical valid
suffix; invalid intervals clear local detector/refinement history and retain
excluded-sample accounting.
  The /3 adapter preserves admitted timestamp precision across consecutive windows
  only with continuous upstream state and unchanged processing basis. Candidate
  and pick times retain each source frame's reported phase.
- An authoritative headless backend, versioned local protocol, revision journal,
  reconnect/resnapshot behavior, and a separate native console.
- Historical waveforms, station products, health and lineage views, offline
  Natural Earth map context, and private local monitored sites.
- Bounded injected acquisition, storage, continuity, shutdown, and recovery
  classification tests.
- A bounded core event lifecycle owner with revisioned identities, atomic
  split/merge lineage and monotonic leases. A bounded storage worker retains
  immutable revision/checkpoint commits and verifies them by replay on recovery.
  Explicit continuation preserves the verified checkpoint and event namespace
  across up to eight retained journals. Receipts expose the file/directory flush boundary; power-loss qualification,
  live scientific association and source qualification remain open. The backend publishes
  acknowledged bookkeeping state to the console's lifecycle panel and processes
  expiry while the console is disconnected.
- Opt-in historical multi-hypothesis association, fixed-depth source fitting,
  and conditional P/S arrival products from external phase references. The Rust
  producer drives revisions, split/merge, withdrawal and modeled lease expiry;
  the console retains separate sources and shows unknown calibrated uncertainty.
- Opt-in independent station PGA/PGV from admitted physical frames, with native
  and explicit causal FIR conversion, finite valid windows, health, delay,
  unknown uncertainty, revisioned lease expiry and client inspection.
- Explicit finite development provider capture with original bytes, read-back,
  reconnect/resume, loss counters and unqualified receipt-clock reporting.
- A separate bounded Rust local-decision lifecycle component with revisioned
  issue/update/escalate/downgrade, target-set changes, cancellation and expiry.
  Caller-owned policy/evaluation references retain provenance. Immutable commits
  retain revision batches and checkpoints, with anchored deterministic replay,
  bounded storage and acknowledgement-before-receipt worker delivery. Explicit
  daemon ownership preserves registered history across restart; read-only CLI
  inspection verifies independently retained anchors. The console displays a
  complete acknowledged decision view. Reference-content verification, scientific
  policy evaluation, hysteresis and notifications remain open.

These are component, development transport, synthetic/fault, or explicitly historical replay results.
They establish no detector accuracy, warning-time, provider availability, or
operational-latency improvement.

## Quick start

The workspace uses Rust 2024 and pins Rust 1.97.0 in
[rust-toolchain.toml](rust-toolchain.toml).

~~~text
cargo build --workspace
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
cargo run -p eewd -- --dry-run
~~~

Fixture capture does not contact a provider. Repeating it in the same storage
directory reports a duplicate and preserves the original immutable record.
The default profile resolves storage through the platform data directory.

For the schema-3 acquisition topology:

~~~text
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml config validate --json
cargo run -p eewd -- --config config/reserved_multi_inflight.example.toml --dry-run
cargo run -p eewctl -- --config config/reserved_multi_inflight.example.toml provider inspect --json
~~~

The [schema-3 example](config/reserved_multi_inflight.example.toml) is
network-free. Dry-run prepares or verifies empty raw and ledger roots.
Inspection classifies retained state without repairing, deleting, or promoting it.

## Historical console

The platform-local connection optionally authenticates development sender
messages. Generate a new private key with
`cargo run -p eewctl -- development-signing-key --output PRIVATE_PATH --json`.
Keep that PKCS#8 file private. Start the daemon with
`cargo run -p eewd -- --serve --development-signing-key PRIVATE_PATH`, then start
the console with `cargo run -p eew-console -- --trusted-backend-key PUBLIC_KEY_HEX`,
using the public pin emitted by the key command. The output contains no private
key bytes and existing key files are never overwritten. Up to eight distinct pins
can be supplied by repeating the console flag during explicit manual rotation.

Pinned connections reject unsigned/tampered, expired, replayed or out-of-order
messages. Reconnect uses a fresh challenge and the existing state snapshot;
scientific identities, leases and replay clocks retain their meanings. The status
rail shows the verified development sender fingerprint. Without these explicit
options, the existing protected-local /3 connection remains available. See the
[signed local byte contract](schemas/local-client/signed-v1/README.md).
Development signatures do not qualify a clock, model or operator, and enable no
network endpoint, external warning delivery or protective action.

For explicit private development replay recovery, add
`--site-registry PRIVATE_SITES_PATH --development-replay-checkpoint PRIVATE_CHECKPOINT_PATH`
to `eewd --serve`. Both parent directories must already exist. Open replay descriptors
by absolute path. The daemon records state before acknowledging state messages or
commands, rechecks the original descriptor and referenced bytes on restart, and
resumes paused with a fresh transport epoch. Original scientific products, replay
policy identities, hysteresis and expiry clocks retain their meanings.

Forward archive policy playback evaluates grouped field revisions and known lease
deadlines, including those crossed by a seek. Visiting unchanged scientific input
cannot renew its lease. Updates at arbitrary cuts and bounded history can still
differ with navigation; rewind starts a fresh preview at its target. Restoring a
saved checkpoint preserves its recorded evaluations. Complete historical policy
equivalence, including backward reconstruction, remains unqualified.

Paused forward archive seeks/steps use the same single blocking worker as replay
preparation, with one latest queued replacement. The owner keeps serving control,
reconnect and host lease expiry at the last committed replay position. It adopts
one complete snapshot only if the starting product cut/epoch still matches;
intervening changes refuse the result for a fresh request. Reset/shutdown cancel
read-only work. Computation time remains separate from owner responsiveness.
Old-session forward controls are refused while a requested session is opening;
they cannot supersede that pending open.
Running-playback settlement and backward reconstruction still execute on the
owner and have no responsiveness qualification from this change.

The checkpoint includes private site configuration and must remain private. Only
persistent sites are supported in this mode; host-clock lifecycle/decision ledger
options are separate. A software, input, site or state mismatch refuses recovery
without rewriting the checkpoint. Use the matching binary to read an older
checkpoint, or choose a separate new checkpoint path. Writes have a five-second
deadline; failure pauses state publication and requires restart/read-back. File
flush and atomic replacement are implemented; directory flush, power-loss durability,
qualified delivery and audit authenticity remain open. See the
[development replay checkpoint contract](schemas/replay-reconstruction/v1/README.md).

The backend owns replay time and scientific product state; the console is a
projection. Close or disconnect the UI without making it the scientific
authority. Start the local backend, then launch the console in another terminal:

~~~text
cargo run -p eewd -- --serve
cargo run -p eew-console
~~~

On Unix, both applications default to `eew-UID/client.sock` under
`XDG_RUNTIME_DIR` (or the temporary directory). Its parent must be a non-symlink
directory owned by the current user with mode `0700`; the daemon creates missing
directories. Custom Unix endpoints have the same parent requirement. Existing
paths are refused. After an ungraceful stop, verify that no daemon uses the path
before explicitly removing a stale socket. Normal shutdown removes only the
socket created by that daemon instance. Windows keeps its local named-pipe
default; endpoint accept failures stop the daemon with an error.

The daemon drains admitted durable site writes before closing its execution owner.
A site-write acknowledgement timeout leaves storage marked uncertain until restart
and read-back; it does not cancel a filesystem operation. Uninterruptible filesystem
I/O can delay orderly shutdown while the admitted write drains.

The map inspector can select an original arrival, direct-motion, source prediction,
source MMI or historical motion field. Row/column controls and map clicks inspect
that field's native cell without changing the painted surface. Missing products
keep their selection and show an unavailable state. Live arrivals remain conditional
references without a countdown.

For a bounded screenshot of the completed authored demo, with the local backend
running, use a new output filename:

~~~text
cargo run -p eew-console -- --frame-report 100000 --screenshot review.png --screenshot-size 1440,900 --screenshot-field arrival-P --screenshot-cell 14,14
~~~

The native wgpu viewport is saved as PNG and the console closes. Existing files
are refused; capture times out after 30 seconds. Omit the field/cell options for
the overview. These screenshots are inspection/demo evidence.

For native frame CPU measurements, use `--frame-report 300`. Add
`--frame-report-running` to deliberately seek the bundled offline demo to T+1 s
and request backend-owned playback. The JSON includes the measured clock range,
sequence range and observed product-buffer changes; check these before treating
the run as active publication. Interrupted measurements carry an explicit error.
The default measures replay end; live and archive reports name their actual mode.
Reports use `eew.frame-report/2`, identify the report-driven repaint cadence,
and exclude GPU completion and display/input latency. Counts must be 1–100000;
invalid or repeated report flags fail before launch. A run that has not finished
within 45 seconds returns a partial error report on its next UI update.

To review the Sites workspace, add `--screenshot-view sites` (or `map-sites`
for its map inspector), select an existing
backend-published site with `--screenshot-site SITE_ID`, and choose
`--screenshot-site-tab overview|arrivals|motion|policy|review|details`.
Capture selection does not edit the site registry. Details screenshots include
exact private coordinates; use authored site fixtures for shareable UI reviews.
The capture destination also accepts `map`, `products`, `stations`, `waveforms`
and `lineage`. Add `--screenshot-focus navigation` to review that destination's
keyboard focus ring in the actual viewport. This requests UI focus, not a
physical keyboard or assistive-technology qualification.
To inspect actual IPC loss or recovery, use `--screenshot-connection lost` or
`reconnected` without `--frame-report`, then stop/restart the local backend.
These wait for an observed disconnect; receipts retain the service/epoch at
the screenshot request. The same 30-second capture deadline applies.

Historical sessions require locally available, permitted waveform data and the
matching metadata/provenance. The repository contains no general provider
waveform corpus. A station candidate or phase pick is not an associated event.
Use eewd or eewctl with --help for their command-line options.

Prepared historical schedules retain losslessly compressed original products,
with a 256 MiB budget for compressed bodies and entry metadata and a 16 MiB
decoded-body limit per product. Exceeding either limit refuses the complete
preparation before replacing the active session. Playback decodes due products
inside the publication transaction. These retention limits do not bound the
earlier scientific preparation peak or qualify whole-application memory use.
Preparation compacts station products as they are generated and releases processed
frames. Original candidate/pick inputs remain until source estimation finishes;
their serialized size is charged against the budget while held. This charge is
a capacity proxy, not an allocation bound. Derived nowcast, source and post-event
stages still build their own output vectors before compaction.

Historical-session schema 3 additionally accepts SHA-256-pinned
`external_stp_phases` file references. The bounded Rust reader retains original
provider rows, detailed phase/quality and exact phase-header origin plus decimal
offset. The archive resolves each observation against admitted StationXML epochs
and retains missing/ambiguous epoch and out-of-session refusals. External phase
sources can have metadata support independently of the waveform channel list.
Provider phase-row coordinates do not supply station geometry. These retrospective
references establish neither system picking nor receipt/availability timing.
Waveform-only schemas 1 and 2 remain readable and schema 2 remains the default.

Historical-session schema 5 permits explicit development station processing:
set `"station_processing": "compensated_anchor_v5_development"` on the descriptor.
This selects the existing compensated response profile, 0.5–20 Hz causal band,
50 Hz resampling, canonical Z/N/E validity and the admitted development assembly
limits. The backend records the actual selection and configuration hash in
`eew.detection-run.summary/3`; the console shows the profile and any processing
refusal. Detector and picker thresholds remain unselected. Admission covers
the declared GSC/PASC/DJJ epochs, response families, 100 Hz integer inputs and
Windows MSVC checks; selection alone qualifies no other input, accuracy or warning.
Omitting the setting preserves legacy processing and summary schema 2, including
on schema-5 descriptors. Schema 5 also accepts the schema-3/4 input extensions.

An optional `ground_motion` inside either historical source configuration enables
named original Boore–Atkinson (2008) reference scenarios for PGA, PGV and up to
three published SA periods. It requires an explicit WNA active-crust region,
fault style, grid (at most 256 cells), `point_surface_projection_scenario`
distance basis and labelled uniform `reference_site` Vs30 scenario. The model
accepts full Mw 5–8, distance below 200 km and Vs30 180–<1300 m/s; native ML,
lower bounds, unknown geometry and incompatible inputs yield unavailable cells.
The existing waveform ML estimate is retained unchanged, so it does not supply
Mw for this model. Prediction children retain the original source revision,
payload hash, lease and cancellation; the console shows native-grid medians,
conditional model scatter and unknown total uncertainty. SA remains available
in textual inspection. These whole-event GMRotI50 scenarios are separate from
finite-window observed motion; the model and site response are unselected and
uncalibrated. The released grid/1 reader remains available. See the exact fields and serialized
parameter names in [FieldConfig](crates/eew-products/src/source_prediction.rs).

For conditional source MMI inspection, add an optional `intensity` alongside
`ground_motion` in the same source configuration:

```json
"intensity": {
  "component_model_id": "boore-kishida2017-gmroti50-to-larger-horizontal/1",
  "gmice_model_id": "worden2012-california-bilinear-no-residuals/1",
  "region": "california",
  "distance_basis": "point_hypocentral_rupture_scenario"
}
```

Each original PGA/PGV prediction supplies a separate child. Boore–Kishida converts
GMRotI50 to the larger horizontal component before the existing Worden relation;
its point-hypocentral rupture-distance scenario is distinct from BA08 Rjb. The
0.01 km reference floor, component scatter, GMICE scatter and MMI clipping are
explicit. The console's conditional source-intensity section inspects native
cells, parent identities, revisions and expiry. Total MMI uncertainty remains
unknown; these conversions at model medians are unselected reference scenarios.
Native ML still cannot supply Mw, unavailable/withdrawn predictions have no MMI,
and neither SA conversion nor PGA/PGV fusion is enabled. See
[FieldConfig](crates/eew-products/src/source_intensity.rs).

In the console's Sites workspace or map-side Sites tab, select a saved private site to inspect the published
source-motion, source-MMI and direct-motion cells containing its nominal
coordinate. Each reference keeps its own native grid, cell centre, product
revision, basis, age, expiry and provenance. These are original cell values;
coordinate uncertainty is not propagated and authoritative site impact remains
unavailable. Missing clocks, stale snapshots, inactive monitoring, future or
expired products and stale contributing samples withhold numeric values.

Historical replay also publishes backend motion references at each saved site's
nominal surface coordinate, using the original source and station inputs through
the same Rust operators. Source motion, component-aware source MMI and direct
finite-window motion remain separate tracks. The Sites tab checks the site
revision and original parent hashes, units and leases before displaying these
point values. The compact reference payload omits exact site coordinates;
coordinate radius, elevation, measured site response and total uncertainty are
not propagated. These conditional development references do not qualify site
impact or enable protective decisions. Edits, rewind, expiry and deletion rebuild
or withhold them; input and message bounds can also withhold references.

Historical-session schema 4 adds an optional `source_development` configuration.
It fits available exact `P`/`S` onsets against StationXML receiver geometry, without
using provider event grouping, source coordinates, quality scores or catalogue
parameters as inferred answers. Availability is onset plus the declared delay;
this is a retrospective modeled schedule, not captured latency. The bounded
constant-velocity search maximizes distinct station support, then observation
support, then minimizes residual RMS. Depth is assumed; probabilities, calibrated
origin/location coverage and magnitude are unavailable. Poor station geometry or
a fit at the search boundary retains a tentative source without arrival fields.

Set the following object on a permitted schema-4 descriptor, then open that
descriptor with the existing historical session action. These values are an
authored development example, not a selected Southern California model:

~~~json
"source_development": {
  "fitting": {
    "model": {"model_id": "uncalibrated-constant-development/1", "p_velocity_km_s": 6.0, "s_velocity_km_s": 3.5, "fractional_uncertainty": 0.1},
    "grid": {"grid_id": "development-scope", "crs": "EPSG:4326", "min_latitude_deg": 34.5, "max_latitude_deg": 35.5, "min_longitude_deg": -118.5, "max_longitude_deg": -117.5, "rows": 21, "columns": 21},
    "fixed_depth_km": 10.0, "residual_tolerance_s": 0.3,
    "minimum_stations": 4, "maximum_hypotheses": 4, "maximum_observations": 64,
    "maximum_distance_km": 200.0, "refinement_rounds": 3, "maximum_evaluations": 2000000
  },
  "availability_delay_nanos": 200000000, "observation_window_nanos": 30000000000,
  "event_lease_nanos": 10000000000, "maximum_updates": 64, "maximum_total_evaluations": 20000000
}
~~~

Source schema 2 preserves unknown origin/location uncertainty as null; the schema-1
reader remains. Arrival bands show only declared velocity sensitivity conditional
on the point estimate, excluding source and clock uncertainty. They establish no
calibrated arrival coverage or warning countdown. The producer records original
phase, metadata snapshot/epoch and interpreted configuration identities. Work,
observation, event-owner or preparation-deadline exhaustion refuses the complete
session before adoption. No source is inferred with fewer than four distinct
supported stations. Regional calibration, natural multi-station accuracy,
global fallback and qualified system detection remain open.

Each `station_metadata` file may declare its own `metadata_source_url` in
schema 6, preserving distinct StationXML retrieval provenance in a multi-station
session. An omitted file URL uses the existing session URL; an explicit invalid
URL is refused rather than replaced by that fallback. Other file kinds and
schemas 1–5 reject this override.

Historical-session schema 6 additionally accepts `system_source_development`.
Put the same fitting/retention/work configuration under its `source` field,
with `availability_delay_nanos` set to zero, and explicitly select compensated
development station processing. Its `indeterminate_phase` is `exclude` by default;
`assume_p` permits conditional P interpretation while retaining the original
indeterminate assessment. S assessments always remain S. Source availability
follows the original pick publication clock and requires the earlier candidate
and exact contributing metadata epochs. This consumer accepts the current
immutable unselected station products; it establishes no picking accuracy.

External and system source configurations can coexist as separate tracks with
distinct producer/identities and input provenance. The same bounded Rust fitter,
lifecycle and publisher serve both. The console shows the track basis and phase
assumptions; unknown calibrated coverage and conditional arrival limits remain.
Omitting the new configuration preserves schemas 1–5 behavior. Calibrated magnitude,
regional calibration and operational qualification remain open.

Schema 6 also accepts `station_motion_development: {}` with explicit compensated
development station processing. It requires no picks or source configuration.
The Rust observer reports absolute Z/N/E peaks and peaks of simultaneous
horizontal/three-component vector norms over each finite valid window. These
are 0.5–20 Hz development measurements, with no broadband/strong-motion-grade,
intensity, interpolation or warning claim. Original units, metadata, health,
available UTC, valid computation-grid interval and unknown source-clock accuracy
remain visible. The released station-observation /1 reader remains unchanged;
/2 distinguishes observed zero, unavailable measurement and unknown uncertainty.
Station positions use the original admitted metadata even when physical motion
is unavailable. Missing or conflicting contributing positions withhold the map
marker; a position alone never supplies a physical measurement or field support.

Native acceleration supplies PGA and native velocity supplies PGV. Fixed 50 Hz
FIR conversion supplies the other measure: 33-tap differentiation adds 0.32 s
of signal delay; 513-tap zero-DC integration adds 5.12 s. A converted value
requires its full valid history; no unknown integration constant or zero
prehistory is substituted for observations. Basis/phase changes, gaps, overlaps
and unavailable/ineligible amplitude windows reset only the affected group.
Original UTC is retained. Grid age and reported core/conversion/instrument delay
remain separate; this replay models zero motion handoff/compute and supplies no
measured latency. Maximum groups/products and lease expiry are bounded in the
optional configuration; exhaustion refuses the complete session before adoption.
Each station group has stable revisions and explicit renewal/expiry operations.

For a separate post-session station inspection, set
`station_motion_development.post_event_review_development: true`. The backend
publishes final review-only PGA/PGV maxima over retained causal windows after the
session and modeled processing finish. It preserves the complete winning original
payloads, times, hashes and missing-data counts, and leaves original science and
policy records unchanged. The [review contract](schemas/post-event-station-motion/v1/README.md)
defines this bounded development result and its limits; broader finalized DSP,
spatial impact and JMA processing remain separate work.

For source-independent development MMI inspection, set
`station_motion_development.mmi_development: true` in the schema-6 descriptor.
Omission preserves existing motion behavior and configuration identities. The
Rust producer applies the existing Worden bilinear relation separately to PGA
and PGV, using the maximum absolute canonical horizontal component and explicit
SI-to-centimeter conversion. Original motion revisions, native/converted methods,
valid windows, delays, quality and coefficient identities remain inspectable.
Zero horizontal amplitude, unavailable history and known clipping have explicit
unavailable conversions. Range clamps are reported. Published conversion scatter
is relation scatter only; total uncertainty and applicability to these short
0.5–20 Hz windows remain unknown. This is causal conversion inspection, with no
fusion, spatial field, finalized JMA, damage, warning or measured-latency claim.
The derived products renew and expire alongside their motion inputs; complete-run
limits count both products before adoption. Released observation readers remain.

For an independent spatial development envelope, add an explicit
`station_motion_development.direct_nowcast` object in schema 6. For example:

~~~json
{
  "grid": {
    "grid_id": "development-local-envelope", "crs": "EPSG:4326",
    "min_latitude_deg": 33.5, "max_latitude_deg": 36.5,
    "min_longitude_deg": -119.0, "max_longitude_deg": -114.5,
    "rows": 4, "columns": 4
  },
  "radius_km": 60.0,
  "decay_exponent": 1.2,
  "extrapolation_radius_km": 20.0,
  "maximum_data_age_nanos": 10000000000
}
~~~

These example parameters are authored development choices. At each cell, the
Rust producer takes the maximum eligible horizontal station amplitude times
`max(surface_distance_km, 1)^(-decay_exponent)` inside the declared radius.
PGA and PGV stay separate; source association is unnecessary. The /1 direct
motion product preserves missing support, supported zero, winning/contributing
inputs, original motion revisions and payload hashes, oldest contributing sample
age, clipping assessment and unknown spatial/total uncertainty. Multiple eligible
instrument groups at one station are withheld. Overlapping windows and nearby
stations remain correlated; no independent weighting is implied.

The backend coalesces simultaneous input changes, revises at sample-age deadlines,
renews while input leases remain and expires explicitly. The console renders the
actual field and exposes original inputs, parameters and cell diagnostics.
Optional MMI uses the existing relation on each attenuated envelope separately;
its scatter is conversion-only and total MMI uncertainty is unknown. The local
operator is not JMA PLUM, calibrated spatial prediction, site amplification,
source fusion, damage prediction or warning policy. Grid age is based on reported
sample UTC; source-clock accuracy and measured latency remain unknown.
Omission preserves existing behavior and configuration identities. Limits are
128 inputs, 1,024 cells, declared age 1–600 s, radius 1–200 km, exponent 0–4,
50 million preparation comparisons and a 120 s offline preparation deadline; the existing
complete-run product cap also applies. Exhaustion refuses adoption of the run.

For waveform-based development local magnitude, set
`station_motion_development.local_magnitude_development: true` in schema 6,
with an existing external or system source configuration. The Rust consumer
uses causal simulated Wood–Anderson horizontal trace amplitudes from the actual
admitted physical waveform inputs. It applies the Hutton/Boore Southern California
relation without station corrections, at 10–700 hypocentral kilometres and
within the declared 32–36.5 N, 121–114 W, 0–20 km request box. This box does not
establish calibrated coverage. The original development ML scale stays visible;
no Mw conversion or known total uncertainty is supplied.

Each source revision exposes per-site/component support, source-conditioned
windows, original motion provenance, clipping and availability in the console.
Overlapping windows remain correlated evidence. Known clipping, stale input,
missing valid history, unknown timing alignment and ambiguous instruments are
withheld. Magnitude-only updates preserve the source lease. The finite causal
filter and admitted band are explicitly limited; magnitude accuracy, saturation,
credible lower bounds, calibration and warning qualification remain open.
Omitting the flag preserves existing configuration identities and behavior.

For explicit lifecycle persistence, add `--lifecycle-root <private-new-directory>`
to `eewd --serve`. The offline backend retains registration and acknowledgement
anchors separately from its immutable lifecycle ledger, and verifies them on
restart. A new root must be previously absent; an unregistered existing directory
is refused. This enables bookkeeping and recovery only. Historical source
preparation is separate; scientific policy and warnings remain unavailable.
Windows directory durability remains
unqualified. The ledger is bounded at 4,096 commits / 1 GiB, with separately
bounded control records; exhaustion requires explicit continuation.

The console's Products view shows retained event IDs, revisions, replacements,
state, evidence references and recorded lease timestamps. Each delta carries a
complete acknowledged owner state, preserving split/merge batches on reconnect.
Storage or lease-clock failure is explicit. Host UTC quality and data age remain
unqualified; recorded deadlines do not provide a client countdown. Oversized
views show unavailable state, and bounded transport history requires resnapshot
when a client falls behind.

To try one project-authored bookkeeping birth with a two-second lease, use a
new absent root whose parent exists, then launch the console separately:

~~~text
cargo run -p eewd -- --serve --lifecycle-root PRIVATE_NEW_DEMO_ROOT --lifecycle-demo
cargo run -p eew-console
~~~

The explicit demo refuses existing roots and predecessor chains. Its record
expires in the background without a connected UI and remains visible on reconnect.
It uses synthetic/fault evidence with no waveform or scientific source. Restart
the same root without `--lifecycle-demo` to retain its history without adding a birth.

To retain separate local-decision bookkeeping, add `--decision-root PRIVATE_ROOT`
to `eewd --serve`. Its root must be separate from event roots and predecessors,
with an existing parent. Existing unregistered directories are refused. The decision
ledger is bounded at 4,096 commits / 1 GiB; control records have separate bounds.
Capacity exhaustion is explicit, and decision continuation remains unfinished.
The offline daemon retains synthetic/fault evidence and enables no scientific
policy, notification or protective action.

For one project-authored decision with a two-second lease, choose a new absent
root and preserve the structured startup output outside that root:

~~~text
cargo run -p eewd -- --serve --decision-root PRIVATE_NEW_DECISION_ROOT --decision-demo
~~~

The daemon logs the registration hash and an acknowledged sequence/commit hash
for independently retained inspection anchors. Enable informational logs with
`RUST_LOG=info` if your environment filters that record. Expiry runs without a console.
Stop the daemon before inspection; restart the same root without `--decision-demo`
to verify its history without issuing another decision. The console's Products
view shows decision identity, revision/action/cause, policy/evaluation/target
references, recorded clocks and storage/lease-clock degradation. Each diagnostic
delta and reconnect snapshot preserves the complete acknowledged owner checkpoint,
including terminal and pruned state. Mode-incompatible or oversized records show
explicit unavailability; a bounded view can recover when publication space returns.
These rows contain no scientific policy evaluation or notification delivery state.

~~~text
cargo run -p eewctl -- decision inspect --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --json
~~~

This clock-free command reports recorded decisions, provenance references,
acknowledged/verified heads, checkpoint identity and any unacknowledged tail.
It preserves bytes and recorded leases, including at full capacity. It does not
verify referenced policy/scientific content or adopt a later tail. The startup
anchors protect the prefix they identify; retain newer acknowledged anchors
separately when stronger rollback detection is needed. Hashes are integrity
anchors, not signatures. Windows directory/power-loss qualification remains open.

To check the bytes behind recorded references, use the separate read-only command:

~~~text
cargo run -p eewctl -- decision verify-content --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --artifact-root LOCAL_ARTIFACT_ROOT --json
~~~

The caller declares a raw SHA-256 content profile: the existing artifact directory
contains files named `<lowercase SHA256>.bin`, whose exact bytes have that digest.
The command verifies software/configuration, policy/evaluation, target snapshot
and evidence hashes across every retained replay-verified commit, including
pruned decisions, earlier producers and any verified unacknowledged tail. It
never acknowledges that tail. Logical target identities and event revisions
remain explicitly unverified. Files are read without rewriting or acquisition.
Byte matches establish neither custody nor schema, scientific or policy validity.

Defaults bound distinct content/target/event references to 16,384, each artifact
to 128 MiB and total artifact bytes read to 512 MiB. `--max-unique-references`,
`--max-object-bytes`, `--max-total-content-bytes` and `--deadline-millis` adjust
those bounds within supported limits. The default 60-second cooperative deadline
is checked between local reads; it cannot cancel a blocking filesystem call.
Ledger replay keeps its separate existing storage bounds. Missing, corrupt,
nonregular, oversized, unreadable or changed artifacts and exhausted limits are
explicit failures. A complete per-artifact report exits nonzero unless all
declared content digests match; inventory/root/anchor errors refuse before a
success report. Use stopped, locally trusted storage; this command supplies no
hostile-filesystem, current-lease, signature, warning or protective-action gate.

To resolve the event identities named by decisions, supply the independently
anchored stopped event history as well:

~~~text
cargo run -p eewctl -- decision verify-events --root PRIVATE_DECISION_ROOT --registration-sha256 RETAINED_DECISION_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_DECISION_SEQUENCE --acknowledged-commit-sha256 RETAINED_DECISION_COMMIT_SHA256 --event-root PRIVATE_EVENT_ROOT --event-registration-sha256 RETAINED_EVENT_REGISTRATION_SHA256 --event-acknowledged-sequence RETAINED_EVENT_SEQUENCE --event-acknowledged-commit-sha256 RETAINED_EVENT_COMMIT_SHA256 --json
~~~

This reads every retained decision command/revision basis and resolves each
unique event reference against exact emitted event revisions, including pruned
state and both continuation chains. Repeated `--predecessor-root` and
`--event-predecessor-root` locate their respective chains oldest-to-newest.
All retained journal locks stay held throughout the check. Each match identifies
the original event commit/generation, producer, revision schema, recorded state,
clock epoch and raw SHA-256 of the released canonical record serialization.
That serialization profile is project-owned JSON, not JSON Canonicalization Scheme.

References outside the supplied event authority and missing revisions are
explicit unresolved results and cause a nonzero exit. Changed or unavailable
history, invalid anchors, incomplete chains and exhausted limits refuse before
output. Matched revisions in verified unacknowledged tails remain separately
marked, including tails in predecessor journals; a successor does not rewrite or
retroactively acknowledge them. The check reads no current clock and adopts no
state. A basis without event references reports `no_event_references_recorded`,
which supports direct observed motion without inventing an associated event.

Defaults bound unique event references to 4,096, binding work to a cooperative
60-second deadline after both bounded histories have replayed, and complete
JSON output to 16 MiB before anything is printed. `--max-unique-event-refs`,
`--deadline-millis` and `--max-output-bytes` adjust these within supported limits
(16,384 references, 300 seconds and 64 MiB). Blocking filesystem calls have no
hard cancellation guarantee. Event/decision evidence classes stay explicit.
Event identity/schema matching establishes neither scientific source or policy
validity nor custody, current leases, referenced evidence content or warning
capability. The original inspectors and byte-only content profile remain available.

A stopped registered decision root can explicitly continue into a new bounded
journal, including when the old journal is full:

~~~text
cargo run -p eewctl -- decision continue --root PRIVATE_OLD_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --destination PRIVATE_NEW_ROOT --software-sha256 CALLER_SOFTWARE_SHA256 --configuration-sha256 CALLER_CONFIGURATION_SHA256 --json
~~~

Retain the returned successor registration/head anchors independently. The source
is sealed against further writes or clock recovery; its existing bytes remain.
The successor inherits the exact verified checkpoint, namespace, decision
allocator, revisions, provenance, class and limits. Local commit numbering starts
at one. A verified later tail is carried explicitly without rewriting old
acknowledgements. Interrupted handoffs can retry only the matching registered
destination. This operation reads no clock and does not evaluate recorded leases.

Supply `--predecessor-root` once per retained decision root in oldest-to-newest
order to `decision inspect`, `decision verify-content` and further `decision
continue` operations. Daemon startup uses `--decision-predecessor-root` in that
same order alongside `--decision-root`; recovery is acknowledged before adoption.
All predecessor registrations, commits, acknowledgements and seals are verified.
Missing, corrupt, reordered or conflicting predecessors refuse startup/inspection.
Decision and event roots and their predecessor roots must remain separate.
Chains stop at eight journals; per-journal quotas remain unchanged. The dedicated
seal controls permit one 4-KiB seal and at most sixteen 4-KiB temporaries, separate
from a saturated journal's data quota. No history is deleted or compacted.

Reference verification covers every retained predecessor and current journal
under their writer locks, including pruned history and all producer versions.
Its continued report uses schema /2 with first/last journal generations as well
as local commit sequences; distinct artifacts are read once within the existing
whole-audit budgets. Original uncontinued /1 output remains supported. Continuation
adds process-recovery evidence, with Windows directory/power-loss and custody
qualification still open.

A stopped registered lifecycle root, including one at capacity, can be inspected
without clock recovery or new acknowledgement. Supply the registration hash and
an acknowledged head from your independently retained trusted records:

~~~text
cargo run -p eewctl -- lifecycle inspect --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --json
~~~

The command verifies the control chain and every ledger commit, and reports
recorded events, checkpoint hash, acknowledged head and any verified later tail.
Leases remain as recorded; present validity is not evaluated. It does not adopt
or repair a tail, initialize a root, or enable warnings. Inspection holds the
existing writer lock until it finishes, so stop the lifecycle owner first.
Ledger and control directories are resolved when opened; later working-directory
changes do not redirect commits or acknowledgements.

To continue a stopped verified journal into a new directory, supply the same
retained anchors and declare the successor genesis producer identities:

~~~text
cargo run -p eewctl -- lifecycle continue --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --destination PRIVATE_SUCCESSOR_ROOT --software-sha256 DECLARED_SOFTWARE_SHA256 --configuration-sha256 DECLARED_CONFIGURATION_SHA256 --json
~~~

Continuation retains every old byte, seals the old writer, and copies the exact
replay-verified checkpoint. Event namespace, allocation, revisions, lineage and
recorded clock state carry forward; local commit numbering starts at one.
The output supplies successor registration/head anchors to retain independently.
An exact interrupted handoff can be retried with the same arguments. Inspection
reports sealed or intent-only roots; they cannot resume writing.

Inspect the successor using its anchors and `--predecessor-root PRIVATE_ROOT`.
For subsequent continuations, repeat that option for all retained predecessors
in oldest-to-newest order. Start its offline owner with:

~~~text
cargo run -p eewd -- --serve --lifecycle-root PRIVATE_SUCCESSOR_ROOT --lifecycle-predecessor-root PRIVATE_ROOT
~~~

Each startup verifies every retained predecessor and seal before applying the
usual conservative clock recovery. Missing or corrupt history refuses startup.
Paths are runtime inputs and may point to unchanged retained roots on another
local storage tier. Chains stop at eight journals; quotas are inherited, old
history is not deleted, and further growth is refused. The dedicated continuation
controls add at most 68 KiB per sealed journal. Hostile directory mutation and
Windows power-loss durability remain unqualified; no warning capability is added.

## Live acquisition status

Schema 4 provides explicit bounded development capture through the existing
SeedLink transport and serial immutable capture owners. Copy the
[development example](config/development_capture.example.toml), configure an
actually permitted provider and its terms/retention record, then enable that
profile. Use a new run directory whose parent already exists outside Git.
Only exact two-character location and three-character channel data selectors
are supported, with up to three selectors at one station.

~~~text
cargo run -p eewctl -- --config PRIVATE_CONFIG config validate --json
cargo run -p eewctl -- --config PRIVATE_CONFIG provider capture --frames 3 --json
# Alternatively, use the configured record cap and Ctrl+C stop path:
cargo run -p eewd -- --config PRIVATE_CONFIG --development-capture
~~~

The committed example is disabled. `eewd --dry-run` validates this mode without
storage mutation or contact; non-dry daemon execution requires the explicit
development flag. Schema 1/2 remain disabled compatibility readers, and schema
3 retains its injected/registered RT0 boundary. No RT0 activation is bypassed.

Each run writes an immutable `start.json`, a `raw/` directory readable by the
existing capture tools, and a bounded `result.json`. An interrupted run without
a final result is incomplete; existing run directories are never reused or
automatically repaired. Reconnect resumes only from a durable cursor within
that run. Receipt UTC offset/uncertainty are unknown, so trusted data age and
captured-latency claims remain unavailable. Real input is identified as
`development_provider`; its `component_only` evidence tier describes isolated
acquisition evidence, not synthetic input or prospective qualification.

The profile caps duration at five minutes and durable records at 4,096. Complete
received frames, including duplicates, are capped at four times the configured
record limit and the configured original-byte limit. Partial-frame and negotiation
reads retain their separate per-attempt protocol bounds. Configured file/storage/
queue and retry bounds also apply. Persistence waits and shutdown drain each have a
five-second observation limit; an unresolved worker outcome is a failed run,
not a confirmed loss or successful capture. Unknown loss at disconnects remains
explicit. Retention is operator-owned; there is no automatic deletion or public
redistribution.

The daemon also supports optional bounded StationXML refresh through
`live_stationxml.development` in the example. Record the metadata host's terms,
enable that profile, and use `eewd --development-capture`; `eewctl provider capture`
accepts raw-only profiles. The daemon derives an exact FDSN response request from
the waveform selectors, excludes restricted metadata queries, and uses the existing
direct HTTPS client with platform certificate verification and no redirect, proxy,
credential, or plaintext fallback. Refresh runs independently of raw capture.
Records pin a durably stored snapshot before entering the bounded normalization
queue. They keep that snapshot across refreshes; failed retrieval never extends
its monotonic freshness deadline. Missing or stale metadata leaves raw capture
intact and normalization explicitly unavailable.

An explicit `--development-station-processing` option, together with
`--development-capture` and enabled development StationXML, feeds verified pinned
records into the shared /5 causal DSP and unselected station detector/picker.
Component deadlines advance while input is idle. Known input loss and continuity
invalidation reset pending DSP and detector state; hard processing or output
failure stops this consumer while raw capture continues. Native envelopes are
retained in `station-processing/products.json`, bounded to 128 products / 1 MiB,
and read back before the separate `station-processing-result.json` is finalized.
Capacity refusal is explicit and preserves the already retained prefix.
This option is disabled by default. It supplies development station products;
source/motion producers, clock qualification and scientific selection remain
open. It does not extend the exact regional/instrument
scope of existing DSP evidence or authorize warnings or protective action.
Mixed recordization can yield no complete frames under the fixed 250 ms component
deadline; frame support counts retain this limitation. Backlogged archive checks
do not establish timely live three-component coverage.

Use `eewd --serve --development-live-shadow --config PRIVATE_CONFIG` to attach
the same finite development station consumer to the local background service.
This explicit mode requires enabled schema-4 capture and development StationXML;
it excludes replay and host-clock ledger authorities. The endpoint is bound before
capture starts. The service survives console disconnection and retains its cut
after the finite capture finishes. Existing development signing and client key
pins also apply. The console shows original channel/capture/metadata identities,
sample and receipt UTC, support and failure counts, connection state and a stated
five-second monotonic receipt-silence limit. Host-clock age is unqualified and
latency unavailable. Replay controls are withheld in live-shadow mode; original
candidate/pick envelopes survive coalescing and reconnect. This mode does not
authorize provider contact outside the configured development profile, extend
RT0 activation, establish live qualification or enable warnings.

Add `--development-station-motion` to this explicit live-shadow command to consume
the same admitted /5 frames with the existing independent 50 Hz, 0.5–20 Hz
station PGA/PGV observer. It is disabled by default and requires both `--serve`
and `--development-live-shadow`. Native and fixed-FIR converted measurements keep
their original input identities, support, coefficient identities and delays;
uncertainty and source-clock accuracy remain unknown. The console displays these
native station products and their support counters. This adds no source estimate,
spatial motion grid, intensity or warning authority.

Motion uses actual same-process processing clocks and a 30-second monotonic lease.
Known input loss, capture failure, lease expiry and finite-capture completion
withdraw the current motion revision while retaining its original measurement
body. A later episode has a new identity. In this mode the existing
`station-processing/products.json` array retains ordered native revisions, bounded
to 512 envelopes / 15 MiB, with capacity reserved for withdrawals. The typed
station-health /2 payload adds motion counters and the motion configuration
identity; the existing candidate-only /1 reader remains supported. Backlogged
archive and injected checks do not establish live coverage or qualified latency.

Add `--development-direct-nowcast CONFIG_JSON` alongside
`--development-station-motion` to project those original station observations
onto an authored local PGA/PGV grid. This default-off option requires the finite
live-shadow service. The file is the existing `NowcastConfig` JSON object
(`grid`, `radius_km`, `decay_exponent`, `extrapolation_radius_km`,
`maximum_data_age_nanos`), at most 65,536 bytes; its exact bytes are retained as
`station-processing/direct-nowcast-config.json` before provider contact.
The operator is the existing local larger-horizontal power-distance envelope,
with unknown spatial applicability and uncertainty. It supplies no source,
calibrated intensity, warning or protective-action authority.

The [live direct /2 contract](schemas/direct-motion-nowcast/v2/README.md) separates
sample-age evaluation from actual computation completion and retains the original
station bodies, revisions and payload hashes. The earliest original input's
30-second monotonic lease limits the field. Input changes and age cutoffs revise
it; idle polling does not. Loss, capture failure and finite completion withdraw
the original body. A lease expiry starts a new identity if other inputs remain.
History is bounded to 1,000 envelopes / 15 MiB, including reserved withdrawals;
the run admits at most 50 million cell/input comparisons and refuses a computation
exceeding 500 ms. These are refusal limits, not measured performance claims.
[Station-health /3](schemas/development-station-health/v3/README.md) records the
literal and derived configuration identities and field/support counters.
The console withholds live fields on disconnect, missing publication timing or
elapsed display lease. Its local elapsed-time projection has unqualified delivery
accuracy; host/source UTC sample age remains conditional. Existing /1 direct and
/1–2 health readers remain supported.

Add `--development-source SOURCE_CONFIG_JSON` to the finite live-shadow service
to associate original unselected station picks through the existing deterministic
source fitter and lifecycle owner. It is default-off and uses the existing
`SystemSourceConfig` JSON object, at most 65,536 bytes. Exact configuration bytes
are retained as `station-processing/source-config.json` before provider contact.
The source consumer is independent of station motion and direct grids. Original
P/S assessments remain; indeterminate exclusion is default and any conditional P
assumption is explicit. Four distinct stations are still required.

[Source /3](schemas/source-revision/v3/README.md) and
[health /4](schemas/development-station-health/v4/README.md) carry actual fit,
publication and monotonic lease boundaries, original inputs/metadata and support.
Loss, failure, expiry and finite completion withdraw products. The console retains
originals and withholds disconnected or display-expired sources and arrivals.
This mode adds conditional source/arrival inspection, with unknown calibrated
uncertainty and clock accuracy; live magnitude and prediction/intensity children
remain unavailable. Its 500 ms computation refusal is not a performance claim.
Warnings and protective action remain disabled.

Saved nominal coordinates now receive separate [backend P/S references](schemas/nominal-site-arrivals/v1/README.md)
from original source/arrival revisions in replay or finite live shadow. The shared
point-source operator evaluates the nominal surface coordinate rather than a
rendered cell. Fast/nominal/slow values show constant-velocity model sensitivity;
source, clock, coordinate-radius and elevation uncertainty remain unpropagated.
Live references use original parent monotonic leases and actual evaluation/publication
clocks. The client withholds expired, disconnected or mismatched references.
Private deletion removes site history at a fresh transport epoch while preserving
original live native products. No qualified countdown or site-impact claim follows.

Metadata profiles allow 1–4 requests, at most 1 MiB per document and 1–20 seconds
per request. Refresh intervals are 10–300 seconds; stale cutoffs range from the
refresh interval to 600 seconds. Metadata and per-record normalization receipts
have separate bounded storage reservations. The run adds `metadata-start.json`,
`stationxml/`, `normalization/`, and `metadata-result.json`; normalized receipts
retain the capture, snapshot, epoch, units and response identities. The daemon's
JSON result contains `capture` and `metadata` summaries. Shutdown allows an
in-flight metadata request its configured deadline plus five seconds to report;
an unresolved worker remains a failure. Waveform receipt-clock quality and data
age remain unqualified. Metadata freshness describes time since retrieval,
not the provider's inventory accuracy. Scientific live processing remains open.

Development refresh uses the versioned `provider-v4` StationXML admission profile.
It accepts ASCII declarations only when the original bytes are all ASCII, records
timezone-free full date-times as UTC under the FDSN convention, and preserves exact
metadata epochs through year 9999. Epoch nanoseconds outside the signed 64-bit
range serialize as decimal strings. Sample and receipt clocks keep their existing
bounds. Original XML bytes, selected parser identity and admission conventions
remain traceable; unsupported calibration stays explicitly unavailable.
This profile also normalizes explicitly declared `count` and `counts` to the
existing canonical digital-count unit. It does not infer missing units or change
unit scales. Original unit spellings remain in the retained XML and decoded
response identity; normalized response models carry the new parser identity.
Offline `waveform normalize` and `waveform assemble` select this profile with
`--stationxml-admission provider-v4`; their default remains `legacy-v2`.
`provider-v3` retains its original unit interpretation. Existing
stored snapshots reopen with their recorded parser version. Rejected metadata
preserves raw capture and the admission failure evidence.

Current waveform admission uses corrected, versioned Rust Steim-1/2 decoding.
It preserves the first sample, respects byte-lane order, integrates with explicit
32-bit wrapping and rejects a mismatching final integration constant. The
`LegacyV1` admission API retains earlier decoding for evidence reproduction;
original captures remain unchanged. Scientific comparisons made with the older
decoder must be refreshed before promotion under this parser generation.

The existing RT0 contracts cover activation, finite storage, loss accounting,
host checks, logs, revocation, and retention. Their implementation does not prove
provider permission, actual host readiness, or a qualified live run. Development
capture does not confer those qualifications.

## Dataflow and timing

~~~text
original payload + arrival/session/clock metadata
  -> bounded capture and integrity verification
  -> waveform admission + exact metadata epoch
  -> typed causal processing and explicit health/reset state
  -> unselected station detection/pick products
  -> authoritative backend journal
  -> versioned local protocol
  -> historical console
~~~

Raw payload capture and the canonical semantic ledger have separate ownership.
Original counts and metadata remain traceable through transformations. Unknown
units, unsupported response paths, gaps, stale metadata, and timing problems
produce explicit unavailable or degraded states.

Sample UTC, host receipt UTC, process-monotonic durations, backend publication,
and client validation are distinct boundaries. Cross-process one-way delivery is
unavailable until endpoint clocks and uncertainty are qualified. Historical
archive playback exposes complete records no earlier than their decoded end;
it supplies no live transport-latency evidence.

The current station-product schema is 3, with compatible readers for earlier
released schemas. Released capture formats 1 and 2 remain readable. No format
upgrade rewrites immutable input evidence.

## Workspace

| Path | Responsibility |
| --- | --- |
| crates/eew-domain | Validated identity, time, evidence, version, and record types |
| crates/eew-ingest | SeedLink/miniSEED/StationXML admission and bounded transport primitives |
| crates/eew-capture | Immutable capture, manifests, integrity, run and exposure ledgers |
| crates/eew-core | Configuration, orchestration, replay, causal processing, capture composition |
| crates/eew-products | Shared versioned scientific product contracts |
| crates/eew-source | Scoped development phase association and fixed-depth point-source fitting |
| crates/eew-detect | Candidate detection, onset refinement, P/S engineering components |
| crates/eew-station | Detector-input integration and station-product envelopes |
| crates/eew-backend | Historical sessions, product state, journal, waveform viewports |
| crates/eew-protocol | Local snapshot/delta, command, lifecycle, and reducer contracts |
| crates/eew-viz | Deterministic rendering and presentation-only map transforms |
| crates/eew-map-context | Bounded offline context package admission and decoding |
| apps/eewd | Headless backend and injected acquisition ownership |
| apps/eew-console | Native historical reference client |
| apps/eewctl | Configuration, diagnostics, capture, replay, and inspection commands |
| research/eew-reference | Locked offline references and evaluation tools |
| xtask / fuzz | Repository checks and parser test harnesses |

The deployment shape is a single-host modular monolith with bounded queues.
There is no operational broker, database cluster, or qualified public feed.

## Development checks

Use focused checks for the changed component during development:

~~~text
cargo test -p eew-ingest
cargo fmt --all -- --check
~~~

Run the integrated code gate before merging a code candidate:

~~~text
cargo xtask ci
~~~

The aggregate includes Rust checks, reference/conformance tests, locked Python
quality checks, deterministic parser cases, and dependency policies.
Documentation-only changes need document/link/consistency checks, not a fresh
scientific benchmark. Hosted CI counts as evidence only when jobs execute.

## License, contributions, and publication

Project-authored source, tooling, documentation, and synthetic fixtures use
[GNU GPL v3.0 only](LICENSE), expressed as GPL-3.0-only. Dependencies retain
their licenses. [NOTICE](NOTICE) records scope and exclusions; the project
license grants no rights to provider data, external references, standards,
models, weights, datasets, coefficients, or separately licensed files.

Contributors must have submission rights and disclose third-party material.
No contributor license agreement is currently used. Packages remain
non-publishable while the reviewed source export, notices/SBOM, provider-rights
decisions, and release legal review are unfinished.

The compiled offline context uses the specifically admitted Natural Earth
package and retains attribution. Other external data remains outside source
archives unless separately admitted. Source licensing does not authorize data
redistribution, public alerting, or scientific or operational claims.
