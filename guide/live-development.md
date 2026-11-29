# Bounded live development

[Guides](README.md) · [Reading the data](reading-the-data.md)

This is an advanced development workflow for a **permitted provider**, not the
default app launch. Start with the [offline demo](getting-started.md) if you just
want to explore ShakeMon.

For existing local SeedLink captures, use the network-free
[recorded regional ingress](reference/recorded-regional-ingress.md) to exercise
multiple connection subscriptions and station-owned processing. Its explicitly
authored processing clocks do not establish live latency or continuous operation.

The explicit [regional provider adapter](reference/development-regional-ingress.md)
pools compatible enabled finite profiles into one v4 connection per provider and
dispatches real verified receipts to bounded station workers. It uses pinned local
metadata and requires new run directories. The separate
[native working-state option](reference/native-working-state.md) supports explicit
cold initialization from a pinned finalized predecessor; interrupted tails remain
unsupported. Neither path has continuous-operation, latency or warning qualification.

## Choose how far to process a capture

| Mode | Entry point | Requirements / scope |
| --- | --- | --- |
| Raw capture | `eewctl provider capture` or `eewd --development-capture` | Enabled schema-4 development profile; finite raw capture |
| Regional station processing | `eewd --development-regional PRIVATE_DESCRIPTOR` | Compatible finite v4 profiles, original pinned metadata and explicit station assignments |
| Regional station monitor | `eewd --serve --development-regional PRIVATE_DESCRIPTOR --regional-station-monitor` | All exact station assignments, up to 64 |
| Regional station health in the console | `eewd --serve --development-regional PRIVATE_DESCRIPTOR --regional-station-view NETWORK STATION` | One explicitly selected station with a fixed connection |
| Capture with metadata | `eewd --development-capture` | Also enable development StationXML |
| Station processing | Add `--development-station-processing` | Pinned metadata and supported /5 processing inputs |
| Local live-shadow service | `eewd --serve --development-live-shadow` | Finite capture plus metadata; separate from replay |
| Station motion | Add `--development-station-motion` to live shadow | Original finite-window physical observations |
| Direct-motion grid | Add `--development-direct-nowcast CONFIG_JSON` | Requires station motion; separate spatial envelope |
| Source / arrivals | Add `--development-source SOURCE_CONFIG_JSON` | Original unselected picks and declared fitting assumptions |

> [!IMPORTANT]
> The committed example is disabled. Record the provider's permission and terms,
> keep raw data and local configuration outside Git, and use an explicit new run
> directory. These modes do not qualify clocks, scientific accuracy, public alerts
> or automated protective action.

For an approved run with the regional monitor, open **Stations** in the console
connected to the daemon's local endpoint. The roster lists every configured
network and station, including routes awaiting verified input. Receipt age is
elapsed time on the daemon's monotonic clock since its latest verified arrival
from that station's current transport session. A loss or reconnect clears the
current receipt until the selected session delivers again. Open the waveform
from a station row, or choose the exact channel under **Waveforms**. Each station
has a separate bounded raw-count preview, with retention for up to 16 channels.
The console can show a retained trace from a lost or stale session as last
observed. Expand **Capture records** in **Waveforms** to see the selected
channel's latest admitted receipt and the verified capture records behind the
displayed window. A window can include counts retained across a transport
reconnect. The **Station processing** details under **Connection and alerts**
follow the first descriptor assignment in monitor mode.

An explicit regional monitor can use the plain journal with
[regional working state](reference/native-working-state.md). With
`--regional-checkpoint`, the first console snapshot waits for confirmation of the
complete initial checkpoint. A cold successor can pin a finalized predecessor
with `--regional-predecessor` and `--regional-predecessor-sha256`. Transport
sessions, receipt clocks and waveform history start fresh.

For a fixed station view, open **Connection and alerts → Station processing** in
the console connected to the daemon's local endpoint. The selected station
shows its configured channels, original admitted receipts, last sample time
and host UTC receipt time. After a reconnect, the current delivery count
waits for a fresh receipt from the negotiated session. The last admitted
receipt stays available for inspection. Events on other regional connections
remain in the regional journal.
The **Stations** view also presents the selected station's journal-admitted
detection candidates and phase picks with their original timing and evidence.
The local display keeps a bounded prefix and counts omitted batches in station
processing diagnostics. The regional source owner and journal retain their
independent data and admission limits.

If the regional descriptor enables verified source fitting, **Events** shows
its admitted event hypotheses, source and magnitude revisions, and linked
P/S arrival fields. The panel shows the original source publication time and
its clock basis. Once a revision is withdrawn or its presentation lease
expires, the current map and arrivals stop using it. See the retained event
records for the original status. An enabled source-prediction track publishes
its original PGA/PGV field for the matching source revision. BA08 requires a
supported moment magnitude. With only local magnitude, the field's original
unavailable cells remain visible for inspection.

When `verified_source_sites` pins a site snapshot, start the local service with
the matching `--site-registry` file. **Sites** shows the regional journal's
original conditional P/S references for matching saved site revisions. Changing
a saved site clears references for the earlier revision. Each reference stays
tied to its original source and arrival revisions and their live lease.

If the regional descriptor enables verified direct motion, the local console
also receives the original observed PGA and PGV grids. These come from admitted
station motion and can appear without source fitting. The map displays supported
cells within their receipt-clock lease and withholds cells that lack coverage.

The local service can answer raw-count viewport requests for an attached
station. Its bounded in-memory history retains admitted integer samples on
their original sample clock. The Station processing panel reports current
delivery independently of retained waveform coverage.

## Configure and run a finite capture

Schema 4 provides explicit bounded development capture through the existing
SeedLink transport and serial immutable capture owners. Copy the
[development example](../config/development_capture.example.toml), configure an
actually permitted provider and its terms/retention record, then enable that
profile. Use a new run directory whose parent already exists outside Git.
Only exact two-character location and three-character channel data selectors
are supported, with up to three selectors at one station.
The schema-4 v4 configuration retains a legacy compact stream/`.D` convention;
formal v4 SELECT interoperability is not established for that profile. The
recorded regional consumer uses the FDSN split stream and `.2D`/`.3D` syntax.

```sh
cargo run -p eewctl -- --config PRIVATE_CONFIG config validate --json
cargo run -p eewctl -- --config PRIVATE_CONFIG provider capture --frames 3 --json
# Alternatively, use the configured record cap and Ctrl+C stop path:
cargo run -p eewd -- --config PRIVATE_CONFIG --development-capture
```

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

Inspect a finalized local run without reopening a provider connection.

```sh
cargo run -p eewctl -- provider support --run-directory RUN_DIRECTORY --json
```

The view reads the bounded `start.json` and `result.json` diagnostics. Each
configured FDSN channel shows observed waveform admissions and refusals, plus
the last admitted frame's capture and session identities. Undecodable, unrouted
and out-of-subscription frames stay outside the channel counts. Transport or
storage failures retain their run scope. Older results without stream diagnostics
report unavailable evidence. The view reports declared retention and the
presence of operator references while keeping their text private. Normalization,
fixture coverage, scientific support and independent rights review require their
own evidence.

## Add pinned StationXML metadata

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

## Process admitted station records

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
the optional source/motion consumers described below require their own flags.
Clock qualification and scientific selection remain open. It does not extend the exact regional/instrument
scope of existing DSP evidence or authorize warnings or protective action.
Mixed recordization can yield no complete frames under the fixed 250 ms component
deadline; frame support counts retain this limitation. Backlogged archive checks
do not establish timely live three-component coverage.

## Connect the console to a finite live-shadow run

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

## Add independent station motion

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

## Add a local direct-motion field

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

To authenticate this input, use a dedicated local development key generated by
`eewctl development-signing-key` and keep its public key in a trusted place.
Sign the exact JSON and add both authentication arguments to the existing
live-shadow launch with direct nowcast enabled.

```sh
eewctl config sign-direct-nowcast --input CONFIG_JSON --signing-key NOWCAST_KEY --output NOWCAST_SIG
eewd --serve --config PROVIDER_TOML --development-live-shadow --development-station-motion --development-direct-nowcast CONFIG_JSON --direct-nowcast-signature NOWCAST_SIG --trusted-direct-nowcast-key PUBLIC_KEY_HEX
```

The detached format uses the `eew.eewd.direct-nowcast-json-signature/1` header
and signing domain. The daemon verifies one bounded read before passing the same
bytes to the nowcast owner. Keep the signature and private key outside the
source tree. [Detached signature format](reference/local-service.md#authenticate-application-configuration).

The [live direct /2 contract](../schemas/direct-motion-nowcast/v2/README.md) separates
sample-age evaluation from actual computation completion and retains the original
station bodies, revisions and payload hashes. The earliest original input's
30-second monotonic lease limits the field. Input changes and age cutoffs revise
it; idle polling does not. Loss, capture failure and finite completion withdraw
the original body. A lease expiry starts a new identity if other inputs remain.
History is bounded to 1,000 envelopes / 15 MiB, including reserved withdrawals;
the run admits at most 50 million cell/input comparisons and refuses a computation
exceeding 500 ms. These are refusal limits, not measured performance claims.
[Station-health /3](../schemas/development-station-health/v3/README.md) records the
literal and derived configuration identities and field/support counters.
The console withholds live fields on disconnect, missing publication timing or
elapsed display lease. Its local elapsed-time projection has unqualified delivery
accuracy; host/source UTC sample age remains conditional. Existing /1 direct and
/1–2 health readers remain supported.

## Add development source and arrival products

Add `--development-source SOURCE_CONFIG_JSON` to the finite live-shadow service
to associate original unselected station picks through the existing deterministic
source fitter and lifecycle owner. It is default-off and uses the existing
`SystemSourceConfig` JSON object, at most 65,536 bytes. Exact configuration bytes
are retained as `station-processing/source-config.json` before provider contact.
The source consumer is independent of station motion and direct grids. Original
P/S assessments remain; indeterminate exclusion is default and any conditional P
assumption is explicit. Four distinct stations are still required.

To authenticate the source configuration, use a dedicated local development key
generated by `eewctl development-signing-key`. Provide a separate out-of-band
public-key pin for source fitting when starting the existing finite live-shadow
service.

```sh
eewctl config sign-source-fitting --input SOURCE_CONFIG_JSON --signing-key SOURCE_KEY --output SOURCE_SIG
eewd --serve --config PROVIDER_TOML --development-live-shadow --development-source SOURCE_CONFIG_JSON --source-signature SOURCE_SIG --trusted-source-key PUBLIC_KEY_HEX
```

The detached format uses the `eew.eewd.source-json-signature/1` header and
signing domain. The source owner consumes the same bounded bytes the daemon
verifies. Keep the signature and private key outside the source tree. The
deployment security owner is responsible for provisioning, rotating and revoking
trusted pins. Provider rights and registered activation remain separate.
[Detached signature format](reference/local-service.md#authenticate-application-configuration).

[Source /3](../schemas/source-revision/v3/README.md) and
[health /4](../schemas/development-station-health/v4/README.md) carry actual fit,
publication and monotonic lease boundaries, original inputs/metadata and support.
Loss, failure, expiry and finite completion withdraw products. The console retains
originals and withholds disconnected or display-expired sources and arrivals.
This mode adds conditional source/arrival inspection, with unknown calibrated
uncertainty and clock accuracy; live magnitude and prediction/intensity children
remain unavailable. Its 500 ms computation refusal is not a performance claim.
Warnings and protective action remain disabled.

## Inspect nominal-site arrival references

Saved nominal coordinates now receive separate [backend P/S references](../schemas/nominal-site-arrivals/v1/README.md)
from original source/arrival revisions in replay or finite live shadow. The shared
point-source operator evaluates the nominal surface coordinate rather than a
rendered cell. Fast/nominal/slow values show constant-velocity model sensitivity;
source, clock, coordinate-radius and elevation uncertainty remain unpropagated.
Live references use original parent monotonic leases and actual evaluation/publication
clocks. The client withholds expired, disconnected or mismatched references.
Private deletion removes site history at a fresh transport epoch while preserving
original live native products. No qualified countdown or site-impact claim follows.

## Metadata bounds and admission profiles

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
not the provider's inventory accuracy. These retrieval checks do not qualify live scientific processing.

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

## Waveform decoding and retained compatibility

Current waveform admission uses corrected, versioned Rust Steim-1/2 decoding.
It preserves the first sample, respects byte-lane order, integrates with explicit
32-bit wrapping and rejects a mismatching final integration constant. The
`LegacyV1` admission API retains earlier decoding for evidence reproduction;
original captures remain unchanged. Scientific comparisons made with the older
decoder must be refreshed before promotion under this parser generation.

## Where this development mode stops

The existing RT0 contracts cover activation, finite storage, loss accounting,
host checks, logs, revocation, and retention. Their implementation does not prove
provider permission, actual host readiness, or a qualified live run. Development
capture does not confer those qualifications.

Continue with [local service and recovery](reference/local-service.md) for
development signing and local endpoint behavior, or the
[contract reference](reference/README.md) for exact payload versions.
