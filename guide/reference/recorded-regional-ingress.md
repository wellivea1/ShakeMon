# Recorded regional ingress

The separate [native working-state option](native-working-state.md) selects
explicit superseded-group retirement and closed input progress, with v2 execution
records. The default v1 behavior below remains.

[Guides](../README.md) · [Bounded live development](../live-development.md)

The daemon can process an explicitly ordered set of existing, verified SeedLink
captures from several connections and stations. It uses the production frame,
miniSEED, metadata normalization, causal DSP and unselected station kernels.
Each station owns its processing state. This finite, network-free adapter is the
first regional integration consumer; it does not establish continuous operation,
native scientific performance or captured latency.

```sh
cargo run -p eewd -- --recorded-regional PRIVATE_DESCRIPTOR.json --recorded-regional-output NEW_OUTPUT.jsonl
```

The output must not exist. Input captures are opened read-only with the released
capture reader. Metadata and capture manifests must match their declared SHA-256
identities. No provider connection, metadata retrieval or capture activation occurs.
The existing schema-1–4 application modes and their limits remain unchanged.

## Descriptor

Use `schema_version: "eew.recorded-regional-ingress/1"`. Paths are private local
paths, resolved from the process working directory; use absolute paths for a
portable invocation. The top-level fields are:

| Field | Contents |
| --- | --- |
| `connections` | 1–8 connection objects, with unique `id` values |
| `stations` | 1–64 unique network/station assignments |
| `metadata` | 1–64 original StationXML snapshot references, at most 64 MiB of XML combined |
| `deliveries` | 1–4096 ordered durable input references |
| `finish_clock` | Explicit authored processing clock for final component release |

The engineering target is six to ten unique stations in one region, with
redundant delivery. That count provides no scientific sufficiency or accuracy
claim. This adapter does not combine unrelated regions to form an event.

A connection object contains `id`, `provider_id`, `host`, `port`, `protocol`
(`v3` or `v4`), `security` (`tls` or `plaintext`), `capture_directory`, and
`subscriptions`. Host, protocol and security describe the **original** delivery;
they produce the existing endpoint identity
`seedlink4+tls://HOST:PORT`, for example. They do not request a connection.
Each subscription has `network`, `station`, and exact `selectors`, such as
`["00_H_H_Z.3D", "00_H_H_N.3D", "00_H_H_E.3D"]` for v4 miniSEED 3 or
`["00HHZ.D", "00HHN.D", "00HHE.D"]` for v3. V4 also accepts an explicitly
empty location, for example `_H_H_Z.3D`; miniSEED 2 uses `.2D`.
These split stream identifiers and combined format/subformat suffixes follow the
[FDSN v4 specification](https://docs.fdsn.org/projects/seedlink/en/latest/protocol.html#station-id-and-stream-id)
(checked 2026-11-14). This consumer checks the actual frame format; `.2D` does not
admit miniSEED 3. Wildcards are refused. The transport's existing broader selector
support remains unchanged. The older schema-4 mode retains its legacy
compact selector convention; its results do not establish formal v4 SELECT
conformance and are not silently rewritten by this adapter.

Each station assignment contains `network`, `station`, and
`selected_connection`. That connection must subscribe to the assigned station;
every subscribed station needs an assignment. This version processes only the
selected connection for each station.

Each metadata reference contains:

- `path` and lowercase `sha256` for the original XML;
- original `provider_id`, `endpoint_id`, `session_id`, `retrieved_at`,
  `source_url` and exact `parser_identity`.

`retrieved_at` is UTC nanoseconds since the Unix epoch. The existing parser
identity selects its released admission convention; the adapter does not invent
retrieval provenance. A snapshot may contain many stations. Each delivery names
exactly one snapshot and cannot fall back to a different metadata epoch.

Each delivery contains `connection`, `manifest_file`, `manifest_sha256`,
`metadata_index` (zero-based), and `processing_clock`. A clock is an object with
integer `utc` (Unix nanoseconds) and `monotonic` (nanoseconds in the authored
processing domain). Delivery clocks must be monotonic in descriptor order;
`finish_clock` cannot precede the last delivery. Original capture receipt UTC
and monotonic stamps remain in the normalization and retain their original
domains. They are not replaced by these authored processing clocks. Consequently
this mode supplies no receipt-to-science, cross-provider clock or live latency
measurement.

## Routing, redundancy and output

The ingress checks provider/endpoint, exact subscription, wire/decoded station,
sequence, metadata epoch, sample rate and the existing normalization contract.
Sequence/resume state belongs to a connection and station. Equal sequence values
at different stations or endpoints have no deduplication meaning. Numerical
sequence gaps remain discontinuities, not counted lost samples. Latest-sequence
repetition with different payload bytes is refused. After exact subscription
checks, the adapter binds the latest in-order wire payload for each station
across its two most recently bound transport sessions. An untracked session
replaces the oldest binding once both slots are filled. This preserves the
payload binding during a reconnect and covers records whose metadata admission
fails. Older sessions retain their original capture receipts.
The resume cursor advances only after successful normalization. The original
bytes remain eligible for retry against a covering metadata epoch. Repeated or
reordered admitted input is recorded and withheld from scientific processing.

Secondary deliveries remain visible with their original capture, metadata,
sample, timing and provider identities. For the most recent matching channel
interval, identical sample bits and compatible relevant metadata can be marked
`equivalent_redundant`; document/provider packaging alone is not a conflict.
Changed sample values, response, units, orientation, position or epoch are
`conflicting_redundant`. Other intervals, including different packet boundaries,
are `unproved_redundant`. All secondary deliveries are withheld from science.
This version provides no seamless failover or partial-overlap reconciliation.

The JSONL output contains a descriptor-hash header, per-delivery original
normalization/receipt and disposition, native products, final station products,
and one `finalization` summary with station counters and per-connection/station
cursors. Refusals are retained explicitly. A missing finalization means processing
was interrupted or failed. The daemon flushes and syncs the output before reporting
completion; it never overwrites an existing output. The journal is a finite
inspection artifact, not a restart checkpoint or a semantic decision ledger.

New headers and finalizations declare `execution_mode: "recorded_replay"` and
`prospective_metrics_eligible: false`. The final evidence class uses the weakest
verified input class with an upper bound of historical scientific replay.
Declared loss controls limit it to synthetic fault injection or weaker.
Station motion results retain original capture classes separately from the
class earned under the replay clock. Legacy recorded journal schemas identify
offline replay even when they lack the explicit eligibility field.

The station runtime can invalidate selected stations for one connection without
resetting stations selected elsewhere. A failed station remains local; an observed
processing-authority clock failure is global and latched. No regional association,
warning decision, external delivery or protective action is enabled by this mode.
Continuous retirement, restart, asynchronous persistence, broader reconciliation
and independent signed shadow delivery remain separate implementation work.

## Recorded segment series

Use a series to exercise one regional station host across several existing
recorded descriptors. Input files keep the same descriptor format and limits.
The host carries transport cursors, pending component windows, signal history
and closed-window progress across segment boundaries. Pinned metadata and
capture roots can vary by segment. Station assignments and connection identities,
including their exact subscriptions, must agree throughout the series.

The series reopens each declared StationXML file at each segment boundary.
When every metadata pin and the file bytes match an admitted snapshot from
the previous segment, it reuses the parsed snapshot. Different provenance or
content pins require a new admission. A change to bytes under the same pin
refuses the segment and leaves any earlier sealed files available.

For local service timing, set `RUST_LOG=eewd::recorded_regional::timing=debug`
before running the replay. The JSON trace goes to the daemon's normal tracing
stream. It identifies when the daemon parses an index row, verifies metadata
and the capture, admits normalized input, completes station processing, stages
a policy row and completes immutable journal promotion. Segment and delivery
ordinals start at zero. Policy ordinals count emitted policy cuts. The trace
preserves elapsed time on the daemon's process clock and a separate local host
UTC mark for pairing with an uploader. Replay availability and historical
sample clocks stay in the original journals.

```sh
cargo run -p eewd -- --recorded-regional PRIVATE_INDEX.jsonl --recorded-regional-series --recorded-regional-output NEW_DIRECTORY
```

The index is newline-delimited JSON. The first row declares the schema and
storage limits. Each segment row pins the exact bytes of an existing descriptor.
One terminal row supplies the authored final processing clock.

```json
{"record_type":"header","schema_version":"eew.recorded-regional-series/1","maximum_segments":32,"maximum_output_bytes":268435456,"minimum_free_bytes":8388608}
{"record_type":"segment","path":"ABSOLUTE_DESCRIPTOR_PATH","sha256":"ORIGINAL_DESCRIPTOR_SHA256"}
{"record_type":"finish","processing_clock":{"utc":1800000005000000000,"monotonic":5000000000}}
```

Each index row has a 64 KiB limit. Only one segment descriptor and its selected
metadata are loaded at a time. Delivery clocks must be nondecreasing across the
whole series. Each input descriptor still needs a valid `finish_clock` for its
ordinary reader. The series uses the terminal index row to finish all stations.
An absent terminal row or content after it leaves the series incomplete.

Use `--recorded-regional -` with `--recorded-regional-series` to feed the
same index through standard input. The daemon seals each segment before
waiting for the next row and keeps the station state in the same process.
Write and flush complete rows as their pinned inputs become available.
Close standard input after the terminal row so the daemon can check for
trailing entries and finalize. The same byte and segment bounds apply.

A segment row can declare `"lost_connections": ["CONNECTION_ID"]`. Before its
first delivery, the host drops pending state for stations selected from those
connections and preserves their closed sample progress. The other stations
continue through the boundary. The journal records the declared loss at the first
delivery's authored clock. It leaves the number of lost samples unknown.

For a series of complete, stopped development captures, add
`closed_capture_epochs` to every segment. For each connection delivering records
in that segment, provide the lowercase SHA-256 of its original `start.json`
and `connection-result.json`:

```json
{"closed_capture_epochs":{"CONNECTION_ID":{"start_sha256":"START_SHA256","result_sha256":"CONNECTION_RESULT_SHA256"}}}
```

Point the descriptor at the connection's original `raw` directory. Provide
every captured manifest once, in original receipt order for that connection.
This mode checks the original descriptor and profile bytes, the stopped
connection counts, and all manifested raw objects before processing a segment.
An unchanged session can carry station state into the next pinned root.
A changed session records an unknown-loss boundary and resets the stations
selected from that connection. Other stations retain their current state.
When one stopped capture contains a reconnect, the pinned result must account
for the additional sessions. Replay places the reset immediately before the
first verified record in each successor session, at that delivery's authored
processing time. It reports the original receipt clocks on either side and
leaves the time and amount of sample loss unknown.

For a stopped capture with a synced flat or confirmed segmented journal, a segment
can also provide `"observed_loss_journal": {"result": "ABSOLUTE_RESULT_PATH",
"sha256": "ORIGINAL_RESULT_SHA256"}` alongside its capture pins. Set every
delivery's clock to the original receipt reading. The reader verifies the
stopped result, its journal digest and counts, and the pinned connections'
membership in that run. For segmented journals it also verifies the pinned
original descriptor, journal layout, each stored segment and its decoded
events, and the terminal accounting. `original_journal_line` counts logical
events across segments, including the header. It applies each verified reconnect's reset at the
journaled host observation, including when another connection delivers
between the loss observation and the first successor receipt. It also applies
an observed loss after the last verified receipt for a transport session that
ends without a successor in the capture. The replay
preserves the host clock domain. Source-clock and warning latency
qualification require separate evidence.
The original receipt clocks and the authored series processing clock have
separate roles. The command only reads the stopped captures.

A segment can also declare `"clock_advances": [{"after_delivery_count": 1,
"processing_clock": {"utc": 1800000000250000000, "monotonic": 250000000}}]`.
The count is local to the segment and must follow at least one delivery.
Advances follow their given order at each count and may follow the final
delivery in that segment. Their monotonic readings must fit between the
surrounding deliveries. Each advance invokes the current station deadlines
without finalizing the host. The journal records the clock and any resulting
frame counts, products, metadata retirements or station failures before subsequent
deliveries. This reproduces the explicitly authored availability sequence.

Set `"native_station_diagnostics": true` in the index header to retain the actual
component, timing, detector and refinement observations for station frames. The
`station_frame_observed` rows keep the existing frame diagnostics, including
canonical validity, the count of valid samples offered to the station processor,
deferred and declined refinements, reset reasons and phase assessment inputs.
Use the authored clock and delivery count to locate each observation. The rows
consume the same output budget as deliveries. This option observes the
unselected native methods and leaves their scientific configuration and original
product envelopes intact.

Channel health combines miniSEED 2 quality flags from records that supply samples
to the assembled window. A set flag takes precedence over a clear flag. A missing
miniSEED 2 flag remains unavailable when any contributing record is miniSEED 3
and none sets the flag. The noise baseline credits only the duration of covered
samples and excludes faulted windows.

With declared physical triplets and station diagnostics selected, set
`"native_station_displacement": true` to measure 0.075–20 Hz displacement on
the native 100 Hz grid. The separate branch uses the admitted instrument
response and integrates in the same stable sections. It requires 105 seconds
of uninterrupted history and withholds peaks during startup. Gaps, basis
changes, and amplitude exclusions clear affected history. The frame row
records output sample bounds, the original capture and response identities,
the displacement coefficient and value digests, validity, the processing
clock, and the valid channel peak in metres. Axes retain their metadata
orientation. This recorded engineering mode leaves the detector and motion
products on their existing band. Scientific P-window and magnitude calibration
remain open.

Set `"native_station_displacement_startup": "response_qualified"` with this
option to qualify startup for each fused response. The daemon selects the first
whole second between 30 and 105 seconds that meets the existing impulse-tail
and guard limits. Its journal records the selected method and each channel's
required history. Both startup policies exclude a short outlier run from the
peak while it is pending confirmation at frame completion. When present,
`peak_end_exclusive_sample_index` bounds that peak's input in addition to the
filter's `valid_from_sample_index`. The fixed 105-second policy is the default.

### Native source diagnostics

The index header can select `"native_source": {"path": "ABSOLUTE_CONFIG_PATH",
"sha256": "ORIGINAL_CONFIG_SHA256", "authority": "RECORDED_RUN_AUTHORITY"}`.
Use the existing [system source configuration](source-models.md). The declared
authority and both configuration hashes are recorded in each segment header.
The source track consumes original native candidate and pick products with
admitted receiver epochs. Recorded advances drive its source lifetime. The
track keeps its configured station minimum, phase admission and source bounds.
With declared physical triplets, the source declaration also pins the detector
configuration and response profile for each station. Candidate streams and
their linked picks must agree with the originating station. Products created
before that station's last continuity reset are withheld.

Add `"native_source_work_budget": "regional_observation_window"` to the index header
to exercise the regional publisher on the recorded timeline. Its update and
evaluation budgets apply over the configured observation window. Its pick
witnesses age out, and it retires receiver context when the station owner
closes the corresponding metadata group. The selected budget and the regional
publisher's configuration hash appear in each segment header. Omitting this
field selects the finite replay publisher, whose budgets cover the entire run.

`native_source_update` rows carry the original source/arrival products and
their authored availability clocks. Declared selected-connection loss closes
only hypotheses that used its affected stations before later input is admitted.
The source update records the affected network and station codes. A source
capacity refusal withdraws the track and leaves native station processing
available. With the regional observation-window budget, saturation instead
withdraws current source products until fitting can resume. Journal rows
include the `source_fit_work` state, the limiting budget and the retry clock
when deferred. Recorded deliveries and explicit clock advances drive recovery.
This recorded development consumer uses unselected station inputs
and has no warning authority. The terminal index row confirms the run ended.

With working physical triplets, independent station motion and the regional
observation-window budget enabled, set `"local_magnitude": true` inside
`native_source`. The declared /5 or /6 response supplies the existing causal
50 Hz Wood–Anderson observer. It requires complete filter history after any
gap, overlap, invalid input or metadata retirement. The recorded source uses
the existing Hutton–Boore development ML relation and at least two distinct
fitted stations. The source conditions already available waveform timing and horizontal amplitudes on its modeled P arrival and the
following 60 seconds.

The optional profile retains up to 90 seconds of admitted waveform inputs and
requires fresh support at the 30-second monotonic boundary. Its source
revisions preserve the existing lease and original arrival-field identities
when geometry and origin are unchanged. The companion
`eew.product.source-magnitude/1` uses the same revision and expiry, pins the
source payload and retains exact station-motion input hashes and waveform
digests. The estimate uses `ML_hutton_boore1987_development` with unknown
total uncertainty and remains ineligible for models that require Mw.
Waveform failure is recorded for its station and its magnitude support is
retired. Candidate and pick processing and independent station motion remain
separate. Processing availability and lead in this mode use the authored
recorded-series timeline.

### Independent station motion

Set `"native_station_motion": {"authority": "RECORDED_RUN_AUTHORITY"}` in the
index header to retain independent observed station motion. This runs the
existing finite-window PGA/PGV observer with bounded station working state.
Station summaries expose its configuration identity, window counters and local
failures. Motion envelopes retain their original physical units and leases.

A declared connection loss records terminal motion products for affected
stations before a replacement is selected. Other selected stations continue
processing. Source association and fit capacity are independent of this track.
All clocks in this adapter are authored, and its products describe experimental
station observations.

### Direct observed-motion nowcast

With station motion selected, the index can also select
`"native_direct_motion": {"path": "ABSOLUTE_CONFIG_PATH", "sha256":
"ORIGINAL_CONFIG_SHA256", "authority": "RECORDED_RUN_AUTHORITY",
"maximum_cell_comparisons": 50000000}`.
The existing direct-motion grid configuration supplies the spatial support
and data-age bounds. The declared comparison limit is positive and at most
50 million. The segment header pins the original configuration and the
resolved projection identity.

`native_direct_motion_update` records the existing experimental PGA/PGV grids.
The publisher consumes original station-motion revisions and their withdrawals.
Reason-coded projection resource refusal withdraws the last published grids
while station motion and source processing continue. The grids retain
unsupported cells, original input references and authored availability clocks.

### Experimental observed-motion site policy

With direct motion selected, the series header can select
`"native_observed_policy": {"path": "ABSOLUTE_CONFIG_PATH", "sha256":
"ORIGINAL_CONFIG_SHA256", "authority": "RECORDED_RUN_AUTHORITY"}`. The pinned
JSON contains one private `site` (the existing monitored-site state), a
`policy` with one `human` profile using `observed_finite_window`, and the
matching source `evidence_class` (`component_only` or
`synthetic_fault_injection`). Select PGA or PGV with explicit thresholds in
SI units, hysteresis and maximum lease.

`native_observed_policy_update` emits the original nominal-site reference
when it changes, the experimental decision preview and its evaluation custody.
Each record includes the authored processing clock and delivery count. The
policy carries exact grid revisions and payload hashes, services decision
expiry on the recorded monotonic timeline, and closes active decisions when
their support is withdrawn. Use a consistent offset between authored UTC and
monotonic time. The decision preview is for audit and has warning and protective
action disabled.

For a stopped run with verified receipt and loss clocks, add
`"clock_basis": "original_receipt"` to `native_observed_policy`. Each segment
must pin the same stopped result through `observed_loss_journal` and supply
closed capture pins and exact original receipt readings. The finish reading
must match the stopped result. Both clocks must advance without regression.
Authored loss, replacement and clock advances cannot supply cuts for this
mode. The original UTC readings retain their unqualified status. A due
monotonic lease expires at the next visited original reading. If the committed
UTC lease runs out first, the prior decision is cancelled at that reading.
The signed policy relay exposes these decisions as archive replay.

The daemon writes a new directory with immutable `segment-NNNNNNNN.jsonl`
files and promotes `finalization.jsonl` after processing the terminal row. Each
segment journal pins the source descriptor and the original index prefix.
Delivery ordinals span the series. Each output file has a 64 MiB limit with
8 MiB per line. The header bounds segment count, total output bytes including
finalization, and the disk free-space floor. A failed read, integrity check, or
output write leaves earlier completed segments available for inspection.
Finalization binds the complete index and preserves the original transport
clocks. The mode uses authored timing and live in-process state. Independent
restart, continuous provider operation and captured latency remain outside its
scope.

### Explicit cold failover

Set `"allow_cold_failover": true` in the series header to retain bounded
comparison evidence. On a segment row, declare loss of the currently selected
connection and add a replacement by station.

```json
{"record_type":"segment","path":"ABSOLUTE_DESCRIPTOR_PATH","sha256":"ORIGINAL_DESCRIPTOR_SHA256","lost_connections":["provider_a"],"replacements":[{"network":"XF","station":"REG01","connection":"provider_b"}]}
```

The replacement must have the same exact subscriptions and frame format for
that station. Every channel needs equivalent samples over the latest selected
interval, with compatible timing and applicable instrument metadata. A proof
records the original receipts, sample and metadata identities, and the
replacement's transport session. Missing, superseded and conflicting
observations leave a visible refusal in the segment journal.

A selected replacement starts with fresh signal history. The host retains
closed physical sample progress across endpoints, including when a former
provider returns. It withholds a whole packet if any part would overlap already
closed time. Admitted replacement inputs must match the witnessed session and
metadata pins. Other stations keep their own state and connection. This
recorded mode exercises declared loss and explicit selection under authored
clocks. It provides no automatic choice, seamless handover, or live latency
qualification.

## Recorded station assembly

### Declared physical station triplets

The recorded series header accepts `native_station_assembly` for a bounded
comparison on actual native station processing. This header selects one triplet.

```json
{"native_station_assembly":{"release":"complete_triplet_or_deadline","maximum_wait_nanos":5000000000,"triplets":[["FDSN:CI_PASC_00_H_H_E","FDSN:CI_PASC_00_H_H_N","FDSN:CI_PASC_00_H_H_Z"]]}}
```

Each selected station declares three distinct sources in one instrument family.
A verified record outside that set is observable as `outside_declared_triplet`.
The coverage rule waits for all three channels to tile every index on their own
native grids. The usual response, timing-precision, orientation, health and
validity checks then decide whether a physical sample reaches the detector.
The source identifiers specify membership. StationXML supplies the orientation.
Use `deadline` with the same maximum for the matched control. Other assigned
stations keep their original processing. Each selected physical processor has
a configuration identity covering the triplet, wait, response and release rule.

Select `precision_aligned_triplet_or_deadline` to allow early closure when
all three channels have unique, continuous coverage and align within the
existing representational precision of the selected window basis. Original
slice times and residuals remain in the frame diagnostics.

A three-source array selects the existing `compensated_anchor_v5` response.
To select the Nyquist-regularized degree-five response for one instrument,
use a triplet entry of this form.

```json
{"sources":["FDSN:CI_GR2__H_H_E","FDSN:CI_GR2__H_H_N","FDSN:CI_GR2__H_H_Z"],"response_profile":"nyquist_regularized_v6"}
```

The regularized processor accepts its explicitly supported response family.
When `native_station_motion` is also selected, its observer requires that same
response generation and the existing 50 Hz, 0.5–20 Hz canonical basis. Native
peaks and causal FIR-converted peaks retain separate support and warmup.
Per-channel diagnostics retain its correction identity, input and output
value hashes and warmup mask when those values are available.

With `native_station_diagnostics`, physical frame rows report how many channels
reached response correction and resampling, their validity counts, the
orientation disposition and the SHA-256 of any available canonical vectors.
The digest uses little-endian f64 bits in sample order, with axes Z, N, E.
A forward packet on a declared component of the selected route can fail
StationXML epoch admission. The refusal preserves its original receipt and
withdraws that station's current motion at the supplied processing cut. It
resets that station's working state while preserving closed sample time. The
direct-motion and source consumers receive that same cut. An auxiliary channel
or a refused packet fully covered by earlier admitted samples leaves the
current station motion alone. Supply explicit processing clock advances to
service expiry during silence.

A pinned stopped regional journal can also prove an explicit SeedLink v4
sequence reset on that station. If sequence zero was refused for a required
metadata epoch, the recorded reader keeps the admitted cursor until a later
receipt in the original captured sequence order normalizes successfully.
The reader binds that order to the exact raw receipts and connection, station,
and original session. Replay without the pinned evidence retains the ordinary
admitted sequence checks.

### Qualified vertical counts

Set `"qualified_vertical_counts": true` in the recorded **series header** to
inspect count-domain candidates for `FDSN:CI_PASC_00_H_H_Z` and
`FDSN:CI_GSC__H_N_Z`. The declaration lists the configured station assignments
and the digest of the selected processing configuration. A series with neither
station reports an empty stream list.

For a bounded assembly comparison the same field accepts
`{"release":"complete_channel_or_deadline","maximum_wait_nanos":5000000000}`.
The maximum uses the existing zero-to-five-second component wait range.
Set `release` to `deadline` to compare the same wait with deadline-only assembly.
Boolean `true` selects the original 250 ms deadline.

Coverage release requires disjoint slices on one exact grid that cover every
sample in the named channel's one-second window. It processes pending windows
in source-time order within the selected delivery route. Another route requires
a verified cold replacement. A partial head waits for more input or its original
deadline. An expired later window can force that older head to close first.
The comparison journals each frame's release reason, first observation,
deadline and window identity. The row's processing clock records when the
caller actually serviced that release. To exercise expiry when a station goes
quiet, supply a segment `clock_advances` entry at the intended monotonic
deadline, with the number of deliveries already observed. A packet-driven
replay can service an expired window on a later tick.
Loss, finish and cold replacement
continue to use their existing explicit boundaries.

The count processor consumes the selected connection's verified vertical
records at 100 Hz. Other selected deliveries for that station and explicit
clock advances can release pending windows at the existing assembly deadline.
An accepted component input can carry a `closed_prefix` when only a suffix
of its original packet reached open windows. Its sample count starts at source
index zero. The recorded cutoff is the start of the last finalized window.
This observation also applies to the native station assembler.
Each count frame preserves its source-sample ownership, metadata basis,
health, input and output value digests, validity interval and detector resets.
The frame's `detector_observations` counts the samples the detector consumed,
its warmup and noise updates, and the times it tested and crossed its opening
threshold. The first test offset starts at the first sample of the valid suffix.
The peak ratio covers those opening tests. It is absent when there were none.
An opening can end before the detector's minimum duration for a candidate.
Candidate envelopes carry the count processor's identity and the unselected
recursive STA/LTA configuration. These candidates appear in the count-frame
journal rows. Native picks, source fitting, physical motion and policy continue
to use their existing inputs.

A declared connection loss discards pending count work and clears filter and
detector history. Closed sample progress survives the loss. An approved cold
replacement withholds any packet that overlaps the last closed count window.
Reset, late-input and refusal rows identify the affected stream. The final
summary reports frames, valid samples, candidates, resets and any outstanding
failure. Counts retain their digital units. This development path supplies no
phase identification, calibrated detector performance or warning authority.
