# Finite regional development ingress v1

[Bounded live development](../live-development.md) · [Contract reference](README.md)

`eewd --development-regional PRIVATE_DESCRIPTOR.json` runs explicitly enabled
finite development profiles through the production v4 connector, immutable raw
capture, pinned normalization and station-owned native /5 processing. It opens
one pooled connection per declared provider. This mode remains experimental;
external warnings and automated protective action are disabled.

Use [recorded regional ingress](recorded-regional-ingress.md) for existing local
captures without provider contact. The regional provider mode requires actual
provider permission, reviewed terms and retention records in each original
schema-4 profile. It does not expand registered RT0 activation authority.

## Physical three-component inputs

With `--regional-working-state`, a descriptor can select the three sources that form a physical instrument at each station. Use full FDSN identifiers from the selected connection's exact subscription. The daemon checks the declaration before reserving the run directories or opening a connection.

```json
{
  "verified_station_assembly": {
    "release": "complete_triplet_or_deadline",
    "maximum_wait_nanos": 2000000000,
    "triplets": [
      ["FDSN:XF_REG01_00_H_H_E", "FDSN:XF_REG01_00_H_H_N", "FDSN:XF_REG01_00_H_H_Z"],
      {
        "sources": ["FDSN:XF_REG02__H_H_E", "FDSN:XF_REG02__H_H_N", "FDSN:XF_REG02__H_H_Z"],
        "response_profile": "nyquist_regularized_v6",
        "maximum_wait_nanos": 7000000000
      }
    ]
  }
}
```

A complete triplet can close its window when each source covers every native sample index. The alternative release setting `deadline` waits for the configured interval. The worker services pending windows during socket silence. Scheduling, queueing and computation can delay service beyond the configured wait. The source-array form uses compensated-anchor /5 correction. The explicit /6 form applies its existing response eligibility and validity checks.

An object entry can override the shared wait for that triplet with
`maximum_wait_nanos`. The shared wait and deadline-only release accept up to
five seconds. An explicit triplet using `complete_triplet_or_deadline` or
`precision_aligned_triplet_or_deadline` can select up to fifteen seconds.
A window opened before all three components have arrived waits at most
eight seconds, so stations starting together do not release their held
windows at once.
The precision-aligned setting uses the assembled window's existing timing
basis and precision limits to accept contiguous, uniquely owned coverage.
Late delivery and incomplete, conflicting or discontinuous coverage retain
the deadline behavior. An object entry can omit `response_profile` to
use compensated-anchor /5.

`compensated_delay_search_v7` selects correction /7 (ADR-0118). It keeps the
/5 design for a response that /5 already corrects. For a longer datalogger
filter it tries equalization delays from 8 up to 50 samples in turn and uses
the smallest one that meets the unchanged accuracy, gain and transient limits.
A linear-phase datalogger filter can need most of that range, which adds up to
half a second of latency at 100 Hz for that station.
Each channel's design records the delay it selected, and the frame's residual
delay includes it. A frame reports a residual delay only when its three
channels agree on it. Installed Southern California setups select /7 for
every triplet; an older installed setup gains it on its next start.

The assembly object can select `detector` as `baer_kradolfer` for a fixed
unselected comparison on the same declared triplets. The default
`recursive_sta_lta` uses the existing producer identities. The alternate
detector has its own producer configuration pin. Component release, physical
preprocessing and phase assessment use the same settings for both methods.

An explicit positive `phase_history_window_nanos` limits the station's prior
arrival history in sample time. The interval starts at its first refined
onset. A candidate crossing at or after the end can take the first-arrival P
assessment path. Later picks within the interval retain the previous onset
for S assessment. This unselected development setting leaves the detector,
refiner, and ground-motion inputs in continuous operation. It is included in
the station's producer configuration pin.

Set `refinement_window` to `crossing_aligned` to score the exact declared
samples before and after each candidate crossing. This unselected refinement
mode reserves one second of additional history to cover frame delivery.
Missing pre-crossing context is a typed refusal. The pick records the
refinement method version, and station diagnostics retain the scored bounds,
winning split, variances, and same-frame polarization.

With crossing-aligned refinement, set `phase_energy_window` to
`crossing_aligned` to measure amplitude growth and the first-motion
background over the same sample bounds. The energy split is at the detector
crossing. Polarization uses the rolling covariance at frame completion by default.
Omit `phase_energy_window` to use the latest retained energy samples.

With crossing-aligned refinement, set `phase_polarization_at_refinement_end`
to `true` to assess the rolling covariance through the last scored sample.
The rolling weighting and warmup are unchanged. The station retains enough
covariance history to cover the refiner's bounded frame overhang. Diagnostics
record the cutoff index alongside the scored bounds.

Set `secondary_s_during_trigger` to `true` for the experimental secondary S
picker on declared triplets. This mode requires bounded phase history,
crossing-aligned energy and refinement-end polarization. It compares
horizontal and vertical energy before and after a candidate boundary inside
one sustained vertical trigger. The existing vertical AIC refiner and S
thresholds assess the proposal after the full post-boundary window. A
secondary pick needs an earlier refined native onset already available to the
station. Successful assessments publish a candidate and S pick together.
The candidate identifies the secondary detector, and the mode is part of
the station's producer configuration pin.

Set `verified_station_diagnostics` to `true` to include frame observations and their completion clocks in the ordered station journal. Each observed native input carries the exact assembly admission clock. Observations identify the original component inputs, release reason, calibration stages, valid samples and available canonical-vector digest. A delivery withheld across a worker generation change retains its capture receipt and the stage where processing stopped. These rows count toward the existing journal bounds. The station's source and observed-motion consumers bind the configured producers for that station. Cold restart requires matching triplets, release rules, waits and response generations. It restores verified closed progress with fresh filter history.

Set `verified_station_displacement` to `"response_qualified"` or `"fixed"` to
observe native-rate displacement on the declared physical triplets. Provide
`verified_station_response_preparation_utc_nanos` for the original sample epoch
to prepare. Station journal rows carry the exact epoch and method. Full frame
diagnostics include displacement in their existing observations. Other runs
record the measurement and sample bounds under `displacement_observations`.
If intake reaches a different epoch without a prepared response, the affected
channel reports
`displacement_response_not_prepared`. Response design happens during the bounded
preparation stage. Identical response and filter inputs can share a design.
Successive runs of one rolling supervisor also share designs while the declared
station set is unchanged. The `station_response_preparation.reused_designs`
count records the shared calculations in that run. Each channel retains its own
snapshot and epoch identity.
The measurement remains experimental.

In working-state mode, a processed station input records `assembly_started_at`
from the original component assembler call. Published advances and the successful
finish row retain the reading used for that operation. These UTC and monotonic
stamps are available with the ordinary journal settings. They identify the
assembly boundary for replay even when detailed frame observations are omitted.
An older row without the field has no exact assembly stamp at that boundary.

## Registered vertical-count observations

A native working-state MiniSEED 2 run can select the registered PASC and GSC
verticals in `verified_vertical_counts`. Subscribe to each exact source on its
selected station connection. The count processor uses read-back-verified raw
records and its own one-channel assembly and recursive STA/LTA state.

```json
{
  "verified_vertical_counts": {
    "sources": ["FDSN:CI_PASC_00_H_H_Z", "FDSN:CI_GSC__H_N_Z"],
    "assembly": {
      "release": "complete_channel_or_deadline",
      "maximum_wait_nanos": 5000000000
    }
  }
}
```

`complete_channel_or_deadline` can release a complete channel window as soon as
its original slices cover the input grid. This registered regional selection
accepts a maximum wait of seven seconds for coverage release. The
`deadline` selection releases pending windows on its timer and accepts a maximum
wait of five seconds. A source entry can override the shared assembly settings
using an object with `source` and `assembly` fields. This lets a longer-packet
channel use a longer bound while the other channel uses the shared settings.

The experimental `precision_aligned_channel_or_deadline` selection uses the
same seven-second ceiling. It releases complete windows when each sample has
one original owner and the existing channel processor accepts the encoded
timing precision and continuity. Partial windows, true gaps and overlap still
follow the ordered deadline path. This value is available only to the verified
regional working-state count lane. The observed timing improvement comes
from historical replays with authored record-availability clocks.

The `qualified_vertical_count_update` journal rows
carry raw lineage, window release, valid sample counts, threshold tests, and
experimental count-domain candidates. Each station result records the selected
configuration, counters and fault state. A true overlap inside a released
window preserves both original slices in the diagnostics, withholds their
count frames from the detector and clears the count filter history. The count
lane resets on a selected route generation change, and a cold successor
withholds packets overlapping the verified native predecessor prefix. These
rows support private count-domain diagnostics. Physical phases, source and
decision products use their own admission paths.

On an unchanged selected route without verified standby or grant handoff, a
first or contiguous packet for an exactly subscribed non-count channel can lack
a StationXML epoch while the registered vertical remains usable. The daemon
journals the refusal and original capture receipt and records a `station_reset`
with `scope: native_station`. The native station resets at that packet in queue
order. Pending count samples and later captured verticals continue under their
existing coverage and timing rules. A missing epoch for the registered vertical
or an unplanned selected-route generation change still resets the count lane.

The verified count lane measures waveform-health continuity between the
actual retained sample boundaries. The health record carries the resulting
gap, overlap or signed residual within the encoded timing precision. A
closed-prefix hole clears health history and discards any pending spike run.
The reported health recommendation applies to the whole emitted window.

Besides the registered PASC and GSC pair, a selection can name the development
verticals `FDSN:CI_DJJ__H_H_Z`, `FDSN:CI_GR2__H_H_Z`, `FDSN:CI_SPF__H_H_Z` and
`FDSN:CI_WSS__H_H_Z`. Their retained records use the same qualified header
profiles, and they pass through the same profile gate, count passband,
unselected detector and health rules. They are outside the frozen EXP-0018
population, carry their own configuration identity, and are never selected by
default. PASC correction continuity stays PASC-only.

A source object for `FDSN:CI_PASC_00_H_H_Z` can opt into the separate
experimental count representation with `"pasc_correction_continuity": true`.
It carries count conditioning across the two admitted +94/+93 µs profiles
when the original owners meet on the uncorrected sample grid and the measured
correction delta matches the encoded-precision boundary. The frame records both
owners and reported UTCs. Candidate crossings and confirmations retain their
original sample UTC across that boundary. The source's `assembly` setting
controls release timing independently.

A source object can also opt into the research-only
`"quiet_hold_across_spike_exclusion": true`. By default a health-excluded
window discards the station's detector, which then needs its full startup
again. With the option, a Quiet detector keeps its state across an available,
continuous window that health excluded only for confirmed causal spikes and
the accompanying unavailable noise baseline. That window feeds no samples,
tests or noise updates, and its frame records `"detector_held_quiet": true`.
The station monitor labels that window *research hold kept the detector*.
Every other exclusion, discontinuity, basis change and non-Quiet state keeps
the original reset. Candidates keep exact original sample UTC across the
skipped window and carry their own processor and lane identities. The count
filter still carries the excluded spike into the next window, and that
residual can cross the unselected threshold. Treat candidates from this
option as unadjudicated research output; thresholds remain unselected and the
option is not a promoted detector change.

## Declared vertical-only motion

A station with only a vertical channel can publish vertical PGA and PGV through
`verified_vertical_motion` (ADR-0114 stage 1b). Name each station's vertical
source, its response correction (`compensated_anchor_v5` or
`nyquist_regularized_v6`) and its single-channel release. Subscribe to the exact
source on the selected connection. A station is either a declared triplet or a
declared vertical-only station, never both.

```json
{
  "verified_vertical_motion": {
    "stations": [
      {
        "source": "FDSN:CI_PASC_00_H_H_Z",
        "response": "nyquist_regularized_v6",
        "release": "complete_channel_or_deadline",
        "maximum_wait_nanos": 5000000000
      }
    ]
  }
}
```

The lane runs the shared detector-input front end on the declared channel and
reads its response-corrected, resampled samples directly. Admitted StationXML
geometry must be vertical; the channel code is never trusted for direction.
Each result is labelled `vertical_only`. Vertical motion understates horizontal
shaking, so no intensity, site decision, source or warning uses it.

`vertical_motion_update` journal rows carry each new window's grid, peaks,
availability reasons and reference capture record before the station view shows
them. A pipeline failure stops the lane, is journaled once and stays visible
until the station resets. Station explorer shows the newest window and counters
while the station is connected and withholds them when the link is lost.

## Independent observed station motion

Select `--regional-station-motion --regional-working-state` to journal
development-band PGA and PGV from the verified station frames. Each observation
retains its actual units, availability, grid, measurement method, processing
clocks and epoch lineage. The result identifies the run's motion authority.
The separate provisional DSP option processes pending inputs in its own lane.

A station reset closes the last motion revision accepted by the ordered journal.
Each withdrawal retains the original measured body. A late computation from a
superseded worker generation is discarded. An ordinary motion refusal is visible
at the affected station while native station processing continues. The terminal
state is `closed` when the finite run and journal complete with all motion heads
closed. An interrupted or failed drain leaves the terminal state unconfirmed.
An absent result also leaves completion unknown. Cold native progress can start
a fresh motion episode with a new run authority and fresh signal history.

## Regional observed-motion grids

With verified station motion selected, the descriptor can also include
`"verified_direct_motion": {"path": "ABSOLUTE_CONFIG_PATH", "sha256":
"ORIGINAL_CONFIG_SHA256", "authority": "FINITE_RUN_AUTHORITY",
"maximum_cell_comparisons": 50000000}`. Use the existing direct-motion grid
configuration for spatial support and data-age bounds. The comparison bound is
positive and at most 50 million. The daemon retains the original configuration
bytes in the primary run directory.

The projector takes station-motion revisions after admission to the ordered
station journal and uses the same run's monotonic clock. The raw records have
already passed capture verification. Journal admission precedes final durable
confirmation of station products. Each grid retains its original station
product identities and payload hashes.

Projection runs off the station workers with 16 pending batches, one in flight,
a 16 MiB shared payload budget and a two-second queue residence ceiling. The
`maximum_cell_comparisons` bound applies to each projection across both PGA
and PGV. The processing summary accumulates comparisons across the run. The
separate `regional-direct-motion.journal` retains grid revisions and final
withdrawals. Projection pressure stops this track and withdraws its last
admitted grids while station processing continues. The run reports an
unconfirmed terminal state if the clock or grid journal cannot confirm closure.
Data-age qualification, warnings and protective action remain disabled.

Set `verified_direct_motion_journal_maximum_epochs` to an integer from 2
through 16 to give the live direct-motion journal bounded epoch rotation.
Each epoch applies the stored, decoded and restored byte budgets and seals
its original grid updates before rotation. The direct-motion result records
the selected journal layout. Policy replay checks that layout against the
sealed grid header and restores the exact original updates in order.

Each emitted grid update records `grid_input_check_clock`, the publisher's
original input lease and expiry check. `station_motion_batch_sha256` identifies
the ordered station-motion envelopes supplied on that call. It is the SHA-256
of the compact serde JSON array of typed `ProductEnvelope` values in admission
order. An idle update has a null batch digest. Active fields retain their
evaluation and completion readings in `live_timing`. Together these values
support exact projection replay from the retained station batches.

A grid whose input lease expires during calculation or at admission is
withheld. Its journal row records `publication_lease_missed` with the boundary,
the lease expiry, and the clock reading that observed it. The same row
withdraws any previously admitted grids in the next revision. The worker
prunes expired station inputs and can reproject using inputs still within
their original leases, including during a quiet interval. Stopped policy
replay verifies the recorded lease boundary and withdrawals. An empty
withdrawal row records the miss without submitting an additional policy
input. The result counts these rows in `recovered_publication_leases` when
present.

Set `verified_direct_motion_interval_millis` in a live regional descriptor to
collect several station batches for one projection. Use a value from 1
through 500. The interval starts when the collector dequeues the first batch.
The collector continues receiving station batches while the projector works.
It hands off up to 64 batches in FIFO order at a time. Up to three completed
cuts can wait for the projector. The projector checks each batch against the
two-second age ceiling. The input queue has 16 slots. The 16 MiB payload
budget covers the queue and all collected cuts. Without the option, the
worker makes a projection per batch.

The direct-motion journal records each original batch digest and offer clock
in `station_motion_input_batches`, with one digest for the full ordered input
array. A cut without a grid change still records its consumed inputs. Policy
receives grid revisions at the selected projection cuts. Idle lease expiry
continues to use the actual processing clock.

## Private observed-motion policy

A finite run with verified station motion and a verified direct-motion grid can
also select one private site. Set `verified_observed_policy` to an object with
`path`, `sha256` and `authority`. Pin the exact configuration bytes. Use an
active site, one human `observed_finite_window` profile and `component_only`
evidence. The [recorded policy reference](recorded-regional-ingress.md#experimental-observed-motion-site-policy)
describes the configuration fields.

After the ordered grid journal accepts a change, the policy worker evaluates
the current grids at the site using the run's host clock. The admission stamp,
evaluation stamp and acknowledged decision revision retain their own timing.
In cut /2, `decision_check_clock` records the actual producer reading used to
check the lease after storing the evidence. Every submitted revision carries
that same UTC and monotonic reading. `acknowledgement_observed_clock` records
when the producer observed the durable acknowledgement. A cut with no new
command has an empty revision list and a null acknowledgement reading. If a
submitted operation has an unknown outcome, publication stops at the preceding
confirmed cut. The reader also accepts complete /1 histories, whose no-submit
check and acknowledgement observation times are unavailable.
An issued or revised lease ends within the remaining grid lease, configured
data-age limit and profile lease. Idle expiry uses the actual servicing time.
The same scientific revision cannot renew an expired episode.

The policy input queue holds up to 16 waiting grids and one in flight, with
a shared 16 MiB payload budget. If either limit refuses an input, the worker
records a `grid_input_gap` cut before evaluating the next admitted grid.
The gap covers the rejected input and the pending inputs discarded with it.
An in-flight evaluation keeps its own outcome. The gap withdraws the current
decision if its lease is still active. A subsequent grid can issue a new
decision under its own lease. Source processing and the original
direct-motion journal continue independently.

The gap records the first omitted grid ordinal and the number of omissions.
Ordinals count nonempty direct-motion updates in journal order, starting at
one. Signed observations mark the corresponding cut with the
`grid_input_gap` status reason. A stopped replay verifies the omitted range
against the sealed grid journal and reconstructs the remaining policy cuts
and ledger acknowledgements. Clock, storage and upstream failures still
close or stop the affected lane according to their recorded outcome.

The primary run's `regional-observed-policy` directory holds the declaration,
numbered cuts, private content objects and the decision ledger. Each cut pins
the previous cut's exact bytes, the current evaluation and any decision
revisions. A cut becomes visible after its referenced content is durable and
the decision owner has adopted any associated ledger acknowledgement.
Ordinary cuts without a revision keep the same ledger head. The directory
contains exact site coordinates. Each fresh run has its own decision authority.

At the 64-identity working limit, the next policy grid first retires the oldest
terminal decision through the acknowledged ledger. A `terminal_prune` cut
names that terminal revision and preserves the original history and allocator.
The signed relay checks the exact prune command, its clock and the resulting
checkpoint. Stopped replay reproduces the retirement from the working view.
The publication and durable ledger retain their own finite storage bounds.

The default declaration limits the run to 512 cuts, 4 MiB per published
object, 4,096 content objects and 64 MiB of publication. With observed policy
selected, the following optional descriptor setting declares four publication
epochs with 512 numbered cuts each.

```json
{"verified_observed_policy_publication_epochs":{"maximum_epochs":4,"cuts_per_epoch":512}}
```

Publication /2 accepts two to sixteen epochs and one to 512 cuts per epoch.
Each epoch has its own object, byte and content count limits. Cut numbers,
hash links, service clocks and the acknowledged decision owner continue across
sequential `epoch-0000` directories. The original configuration and the
decision ledger stay in the publication root. An expiry can refer to an issue
whose content was verified in an earlier epoch. The relay preserves one cut
chain and refuses to pass a missing predecessor. The stopped result pins the
exact declaration as `declaration_sha256`.

The decision ledger has its own quota. Inspect `verified_observed_policy` in
`result.json` for queue losses, closure and storage failures. An unconfirmed outcome leaves the last published
cut and its original lease available for inspection. Host UTC is unqualified.

With `--serve --regional-station-monitor --site-registry PRIVATE_REGISTRY`, the
local endpoint can also publish the current development decision for the one
configured observed policy. An active result requires the exact saved site and
profile, acknowledged policy cut, and original current direct-motion parent.
An original scored cut can also show that the site evaluated below its issue
threshold while that assessment and parent remain current.
The active result carries its deadline on the daemon's monotonic clock. A
reconnect keeps the producer's deadline and revision. The separate signed
regional policy observer continues to report recorded cuts on their original
clocks. Both paths have warning and protective-action capability disabled.

With publication epochs enabled, the worker continues its active decision
ledger when one MiB or one commit slot remains. It seals the acknowledged
segment, opens the next `decisions-NN` directory and publishes a
`ledger_continuation` cut. The cut keeps the same decision authority, lease
clock, checkpoint and decision identities. Ledger commit numbers restart in
the new segment, and the policy cuts keep their original order and hash links.
The signed relay verifies the seal and continuation commit. Stopped replay
recreates the original segments, acknowledgements and cuts.

At most seven decision ledger segments can serve one publication. The final
generation is reserved for explicit clock retirement after the producer stops.
The retirement command verifies and stages the sealed ancestors along with
the latest published ledger prefix. A publication-wide lock blocks clock
retirement throughout live rollover, including while the old ledger writer
is closed. Station and source state continue on their own paths.
All outputs are experimental diagnostics with warning capability disabled.

### Replay a stopped policy

Keep the stopped run directory and its original SHA-256 for `result.json`.
For a run with a closed direct-motion journal, all policy batches admitted,
and measured service clocks (cut format 2), use the following command.

```sh
cargo run -p eewd -- --replay-regional-policy /path/to/run/result.json RESULT_SHA256
```

The daemon reads the sealed direct-motion grid batches in order and re-evaluates
the private site using the original configuration, grid admission times and
service clocks. It recreates the decisions in temporary storage using the
recorded producer identity. It compares each complete policy cut, retained
content object, ledger commit, registration and acknowledgement with the
original. A successful comparison prints their counts and the terminal cut
and checkpoint hashes. A missing clock, accounting discrepancy, or content
mismatch exits with an error. This comparison begins at journaled grids.
Source-clock accuracy and field warning latency require separate evidence.

### Inspect an original regional event cut

Keep the stopped run directory and the independently recorded SHA-256 values
for `result.json` and `regional-source.journal/finalization.jsonl`. Select the
original processing monotonic time in nanoseconds from the source journal.

```sh
cargo run -p eewd -- --inspect-regional-event-archive /path/to/run/result.json RESULT_SHA256 SOURCE_FINALIZATION_SHA256 PROCESSING_NS
```

When several cuts share that clock, add `--regional-event-archive-ordinal`
with the original zero-based journal ordinal. The header is ordinal zero. The
command checks the accounting and all source segment pins before it returns
the selected original batch, including its source, magnitude, P/S arrival or
cancellation envelopes as published. It retains the original station admission,
source processing, and regional run clocks. Host UTC remains unqualified.
This is a read-only inspection of the recorded source history. Historical
waveform reconstruction uses its own replay path and authority.

In the desktop console, choose **Events** → **Inspect sealed regional
journal** and enter the same inputs. The inspector uses `eewd` beside the
running `eew-console` executable. The recorded source, magnitude, P/S fields,
and cancellation details appear in a separate read-only window.

## Native source and arrivals

With `--regional-working-state`, the descriptor can include
`"verified_source": {"path": "ABSOLUTE_CONFIG_PATH", "sha256":
"ORIGINAL_CONFIG_SHA256", "authority": "FINITE_RUN_AUTHORITY"}`. Supply the
existing system-source configuration and its explicit phase policy. The
original bytes are retained in the primary run directory.

For an authenticated source input, sign the JSON with
`eewctl config sign-source-fitting` and use its detached signature together with
an independently pinned public key when starting the regional run.

```sh
eewd --development-regional DESCRIPTOR_JSON --regional-working-state --regional-source-signature SOURCE_SIG --trusted-regional-source-key PUBLIC_KEY_HEX
```

The `verified_source` SHA-256 pin still applies. The daemon verifies both the
digest and the source signature before preparing provider intake. It retains the
verified JSON as `regional-source-config.json` and the detached signature as
`regional-source-config.sig`. The source declarations record the signature and
signer digests for authenticated runs. The configured model and its content
identity are derived from the original JSON. [Source-fitting signature format](../live-development.md#add-development-source-and-arrival-products).

The independent source worker admits receiver epochs only from selected,
verified captures and takes original native candidate and pick revisions after
ordered station journal admission. Its bounded queue and
`regional-source.journal` are separate from the grid projector. Loss of a
selected station generation drops its pending candidates and observations and
closes hypotheses that used them. The withdrawal records the affected network
and station. Source pressure withdraws the last source and arrival heads while
station processing and observed motion continue. Native picking and source
accuracy remain unselected.

The regional source worker retains exact pick witnesses for the configured
observation window starting at each original pick's monotonic availability.
Picks whose original windows have closed are withheld. The worker applies
`maximum_updates` and `maximum_total_evaluations` to fitting updates started
within the same rolling monotonic observation window. A saturated window
withdraws current source products and records a `source_fit_work` deferral with
the limiting budget and earliest monotonic retry time. The worker continues
admitting bounded input and retries with the still-eligible observations when
work ages out, including during quiet input. The journal records resumption.
Each fit also respects `fitting.maximum_evaluations` and the computation
deadline. A search that consumes the full per-fit limit in regional mode
withdraws current products and records a `fit_evaluations` deferral. It
charges the full allowance and retries after the current observation window.
Fitting deadlines, a whole-window budget smaller than the per-fit limit
that is exhausted on an initial search, and structural resource refusals
close the track. Successful fit counts cover the full run. An aborted search
against the remaining window allowance spends that allowance before retry.
When input fails an availability check, the source summary separates
pre-reset products, elapsed monotonic processing windows and onset times
that fall ahead of host UTC or outside the configured onset-age window.
The onset comparisons use unqualified host UTC and the original onset times.
The worker drops receiver context when the native station closes the exact
superseded metadata group. Already admitted source observations retain their
original metadata pins, and other stations keep their receiver context.
The revising source owner releases terminal working records after constructing
their final product batch. The journal retains terminal revisions and the
allocator continues issuing unique event identities.

With declared physical triplets and `--regional-station-motion`, set
`"local_magnitude": true` inside `verified_source` to enable provisional local
magnitude for those instruments. The station owner runs the same causal
Wood–Anderson kernel and 90-second rolling source history as the recorded
regional adapter. It adds sample counts, processing clocks and digests to
the ordered station journal alongside the original motion revision. The
waveform values stay in bounded process memory. Only a verified station batch
admitted to that journal can supply the source worker.

The source revision retains the development ML scale and the companion
magnitude product binds its exact source parent and original motion inputs.
Both share the source's monotonic lease. Station loss withdraws affected
sources and clears their station waveform histories. A scoped waveform failure
retires only that station's magnitude evidence. Independent motion, picks,
and unaffected stations continue. Site references and forecasts consume the
source and arrival products. A forecast model requiring Mw withholds values
on a development ML source. The mode uses the existing unqualified host and
sample clock boundaries and carries no warning authority.

Add `"verified_source_sites": {"path": "ABSOLUTE_SITE_SNAPSHOT_PATH",
"sha256": "ORIGINAL_SITE_SNAPSHOT_SHA256"}` alongside `verified_source` to
project conditional P/S arrivals at private nominal sites. The file contains
an array of existing monitored-site records with local-file persistence.
The daemon retains the selected bytes in the private primary run directory.

The separate `regional-site-arrivals.journal` uses the original source and
arrival envelopes after their journal admission. Each reference carries the
site revision, parent hashes and the earliest applicable monotonic lease.
The journal's `source_dispatch_clock` records when the admitted source heads
were offered to the site worker. A
missing, withdrawn or expired source yields a value-free reference when
there are no other current sources. Sites outside the declared grid receive
an explicit unavailable result. These references give conditional arrival
times and carry no decision or warning authority.

An optional `"verified_source_prediction": {"path": "ABSOLUTE_REQUEST_PATH",
"sha256": "ORIGINAL_REQUEST_SHA256"}` selects the existing bounded source
prediction request from [source models](source-models.md). The daemon retains
the original request in the private primary run directory and writes
`regional-source-prediction.journal` from the source revisions admitted by
the regional journal. Each field binds the original source envelope, model
coefficients and request. It inherits the original monotonic source lease.
Tentative geometry, a missing compatible Mw and an out-of-scope cell produce
explicit unavailable results. An expired or withdrawn source closes its
dependent fields. This experimental forecast track carries no warning authority.

With both projections selected, an optional `"verified_conditional_source_policy":
{"path": "ABSOLUTE_POLICY_PATH", "sha256": "ORIGINAL_POLICY_SHA256",
"authority": "PRIVATE_RUN_AUTHORITY"}` selects one active private site, the
`component_only` evidence class and one human `conditional_source` profile.
The policy's `site` matches the exact configured site snapshot. The profile
declares PGA or PGV, a positive SI exceedance threshold, a minimum nominal S
lead, explicit levels and a maximum lease. Its velocity model matches the
regional source configuration.

`regional-conditional-source-policy.journal` pins each assessment's original
forecast, arrival, source and event-hypothesis envelopes. Evaluation joins the
same source revision across the projections and checks both leases. Compatible
inputs yield conditional model aleatory probability through the lead cutoff.
An unavailable prediction can still carry the modeled nominal lead. These
private assessments are experimental diagnostic products with warning
capability disabled.

The same selection registers the source event owner in the fresh run's private
`regional-source-events` directory. The source worker adopts an event batch
after the existing ledger commits and acknowledges its original command and
clock. It withholds the batch if acknowledgement misses the source update
deadline. The header and final source summary identify the registration and
acknowledged head under `registered_event_ledger`.

The separate bounded worker in `regional-conditional-source-decisions` retains
the admitted assessment and its four original envelopes. It records
acknowledged issue, revision, withdrawal and expiry for each source and site.
Each issue and update cites the exact typed event revision. Each decision lease
respects the original UTC and monotonic deadlines. The daemon records the
directory and declaration SHA-256 in `signed_decisions.declaration`. With both
roots stopped, independently retained anchors can be checked with
[`eewctl decision verify-events`](ledgers.md).

Use `eewd --serve --endpoint LOCAL_ENDPOINT --development-signing-key KEY
--regional-policy ABSOLUTE_DECISION_DIRECTORY DECLARATION_SHA256` to follow
that publication. The relay verifies the acknowledgement, reconstructs the
assessment from the retained parents and signs the resulting local decision
view. The existing `eewctl decision receive-shadow` command authenticates it
using the explicitly trusted public key. These are experimental human-policy
records with warning and protective-action capability disabled.

## Verified cold standby

With `--regional-working-state`, a fresh verified capture can declare one
standby connection per station. Use the same exact channel subscriptions and
frame format on the distinct configured provider connections.

```json
{"verified_standbys":[{"network":"XF","station":"REG01","connection":"provider_b"}]}
```

An observed transport loss on the selected connection can promote the standby
if every channel has a verified, compatible copy of the latest selected
interval. As the primary advances, the standby can prove overlap against the
new primary receipt even when it already sent samples from a later interval.
Standby transport loss, dropped inputs or normalization refusal invalidate
earlier overlap. The journal records the proof or the reason the
handover was withheld. A selected standby starts fresh signal processing and
withholds whole inputs that overlap closed sample time. It requires the
witnessed standby session and metadata pins. After a standby transport loss,
a new session on that connection must match the latest verified interval for
every channel. The journal retains those overlap packets as evidence, and
subsequent verified input starts fresh processing beyond closed sample time.
The route stays on the standby once selected. With `--regional-checkpoint`,
the confirmed cut binds the selected route and session generation to bounded
original per-channel overlap witnesses. A cold successor verifies those
witnesses against the pinned input, restores the closed physical frontier and
waits for a new all-channel overlap on the standby before warming. A station
with an incomplete witness set withholds input while the other stations
continue. A cut taken before promotion keeps the configured primary, and
captured input beyond confirmed progress remains subject to unknown-tail
withholding across both configured routes.

This option uses verified working ingress and excludes provisional DSP.
Sample loss at the handover remains unknown.

## Descriptor

The strict JSON schema identity is `eew.development-regional/1`. Unknown fields
are refused. Paths to original TOML and metadata files are absolute; hashes are
lowercase SHA-256 of their original bytes.

```json
{
  "schema_version": "eew.development-regional/1",
  "format": "mini_seed3",
  "connections": [
    {
      "id": "provider_a",
      "profiles": [
        { "path": "ABSOLUTE_STATION_PROFILE.toml", "sha256": "ORIGINAL_SHA256" }
      ]
    }
  ],
  "stations": [
    { "network": "XF", "station": "REG01", "selected_connection": "provider_a" }
  ],
  "metadata": [
    {
      "path": "ABSOLUTE_ORIGINAL_STATIONXML.xml",
      "sha256": "ORIGINAL_SHA256",
      "provider_id": "original-metadata-provider",
      "endpoint_id": "original-metadata-endpoint",
      "session_id": "original-metadata-session",
      "retrieved_at": 1800000000000000000,
      "source_url": "https://metadata.invalid/original.xml",
      "parser_identity": "ORIGINAL_ADMISSION_PARSER_IDENTITY"
    }
  ],
  "metadata_rights_reference": "Reviewed terms for the original metadata",
  "station_queue_capacity": 4
}
```

Placeholders are intentionally unusable. `format` is `mini_seed2` or
`mini_seed3`; one representation is requested, avoiding duplicate representations
of the same physical stream. Each original profile must already pass its existing
finite development readiness checks, use v4, and disable per-station live
StationXML retrieval. This consumer translates the exact profile selector
`00_HHZ.D` to the FDSN wire selector `00_H_H_Z.2D` or `00_H_H_Z.3D`.
Use `_HHZ.D` for an empty location. It sends `_H_H_Z.2D` or `_H_H_Z.3D`
and admits only records with an empty location and matching pinned StationXML.
Use `locationCode=""` in the original StationXML for that channel. Wildcards and
the display placeholder `--` are invalid in a profile selector. The original
TOML and StationXML bytes are retained.

One connection permits 1–64 original station profiles with identical provider,
endpoint, transport/frame/timeouts, retry, finite policy, capture queue and
terms/retention settings. Duplicate stations in a connection are refused. There
are at most eight connections, 128 original profiles, 64 physical station owners,
and one connection per provider and endpoint. Every subscription needs a station
owner; its selected connection must subscribe to it. A secondary connection can
be inspected for exact redundant equivalence but cannot replace the primary.

The first profile in each connection supplies its new run directory and raw
capture root. Other original profile run paths are not created. Every run parent
must already exist outside Git; atomic directory creation refuses reuse, aliases
and concurrent ownership. Metadata admission and all profile/assignment checks
precede provider contact. Pinned snapshots retain original bytes, provenance,
parser identity, epochs, response and units. No metadata network request or
freshness qualification is performed in this mode.

## Capture, processing and pressure

Each connection independently negotiates all its stations and reconnects using
durable per-station cursors. Original provider, endpoint, actual transport session,
wire sequence, frame bytes and once-stamped receipt clocks remain in the released
raw capture v1 objects. The raw writer persists and reads back before station
dispatch. This capture-first adapter does not remove persistence latency.

For the new pooled mode, only a byte-identical repeat of the latest station
sequence is skipped. Changed resume overlaps and older unproved overlaps are
retained when their transport identity is new. Reusing one identity with changed
bytes in the same session reaches the existing immutable-collision refusal; it
stops the connection and remains an unresolved frame, never an overwrite or a
duplicate success. An unsubscribed wire station is retained with an explicit
unrouted hash identity, without a physical station, cursor or scientific admission.
Numerical sequence discontinuity alone does not establish sample loss.

Set `"verified_buffered_capture": true` in the descriptor to read ahead within
each connection's configured capture capacity. Each original profile must
provide at least two capture slots. The cap includes one in-flight write and
the ordered queue behind it. The connection reserves the existing byte and
record budgets, stamps each complete frame once, and dispatches to stations
only after durable capture and read-back. A refused staged frame has a
separate exclusion. An unconfirmed write remains unresolved. This option
supports confirmed checkpoints and excludes provisional DSP.

The acquisition summary uses `eew.seedlink.capture.summary/6` and records
`verified_intake` with the configured limit, peak pending inputs and maximum
monotonic wait for an observed persistence outcome. The capture journal records
`verified_intake_waiting` with the current count, bytes and oldest pending age
when the reader pauses at a reservation or slot limit.

Set `"verified_raw_capture_epochs": {"records_per_epoch": 512, "maximum_epochs": 8}`
to store a connection's original capture objects in successive directories
starting at `raw/epoch-0000`. Each layout allows 1–4096 records per directory
and 2–64 directories, with enough slots to cover each connection's registered
record limit. The daemon verifies the complete chunk and manifest pairs in
each full directory before it creates the next one. Receipt identities and
transport sessions carry across directory boundaries, and station processing
continues in order. The original run policy covers all directories together,
including record and byte limits, free-space stops, duration, and reconnects.
The recorded regional reader and cold checkpoint recovery use the layout
retained in the original `start.json`.

The installed Southern California profile uses 48 capture slots and 64 records
per raw directory, with up to 64 directories per bounded run. The installed
launcher can reuse a valid earlier metadata cache with these settings. Earlier
descriptors and recordings retain their original pins.

For each station, the configured capacity of 1–64 waiting references applies
separately to its configured primary, its verified standby (if present), and
all other redundant routes combined. These limits preserve admission capacity
for the primary and standby during redundant bursts. The station processes
admitted references and capture grant barriers in queue order, with at most one
record in flight and one queued grant control message per subscribed connection.
Two science slots run blocking work outside the async executor. Each physical
station owns its processor, selected input cache, normalization cursors and
failure state. Native products are written incrementally and are not accumulated
into a lifetime output vector.
When a station's last subscribed connection finishes intake, the station drains
its queued deliveries and closes its motion heads while other stations can
continue receiving data.

Full primary queues, primary normalization refusal, connection failure and
excluded input invalidate only stations selected from that connection. A reserved
generation counter cannot be hidden by a full queue. Queued older generations and
results overtaken by invalidation are withheld. Redundant queue loss cannot reset
the primary. Global receipt/processing clock or raw-integrity failure stops all
connections and withholds subsequent native results. Observed queue residence and
receipt-to-processing intervals are monotonic host measurements; they do not
qualify source clocks, sample age or warning latency.

Each transport-failure event retains `loss_observed_at` on the run's host clock
before the scoped continuity invalidation. The event reports sample loss as
unknown. This reading locates the host's observation, independently of any
provider failure time or missing sample count.
When the flat journal closes and syncs successfully, `result.json` records the
SHA-256 of its emitted bytes alongside the byte and line counts. Segmented
journals retain their segment and terminal receipts.

The separate journal queue holds 1024 records. Its dedicated writer checks a
64 MiB total / 8 MiB line bound and the configured storage stop floor. Journal
pressure/failure explicitly stops the run. Raw capture retains its original
duration, record, received-frame, byte, file, storage, retry and deadline limits;
none are raised by pooling. Station, capture and journal drains and result
writes each have a five-second observation limit. Timed-out operations
report an unknown outcome. A storage worker can finish after the deadline
while retaining ownership of its original files.

## Consecutive capture grants on loopback

In working-state mode, a connection can list successor profile groups with
independent hashes. By default, the daemon verifies every profile before it
reserves a run directory or contacts a peer.

```json
{
  "id": "archive",
  "profiles": [{"path": "ABSOLUTE_FIRST_PROFILE", "sha256": "FIRST_SHA256"}],
  "verified_capture_successors": [
    {"profiles": [{"path": "ABSOLUTE_NEXT_PROFILE", "sha256": "NEXT_SHA256"}]}
  ]
}
```

This development mode uses literal loopback addresses for every connection in
the descriptor. Each successor requires a fresh run directory and retains the
same provider, session configuration, and terms record. Each run applies its
own capture limits. A successor starts after an eligible bounded stop,
successful raw read-back, and acknowledgement from each subscribed station's
queue. Successor storage reservation has a five-second observation limit.
Final raw read-back on each route times out after five seconds without
verifying a record. A timeout or inaccessible store leaves that route's
read-back unconfirmed and withholds its pending successors. Independent
routes can finish their own read-back and start later grants. The journal
records the affected route and why verification was unconfirmed. A missing
or inconsistent acknowledged object stops the regional run. Shutdown, safety
stops, and unconfirmed drain outcomes also withhold pending successors. A late
reservation may leave files in its reserved directory without opening a
transport session. The regional result records whether the plan completed.

The daemon records the cut before the successor can deliver. By default the
selected route preserves closed progress and sequence admission state and resets
signal continuity with an unknown sample loss. Independent routes can
continue. Every grant's `start.json` and `connection-result.json` records its
ordinal and root. The first run directory owns the regional result and
journal. Each grant's `connection-result.json` records `capture_read_back`
with the start and outcome clocks of directory verification when that stage
runs. Compare the monotonic readings from the same daemon run for elapsed
time. Up to four readers per grant verify the original manifest and chunk
pairs. Incomplete verification withholds the successor.

A later run can use a complete stopped plan as its cold predecessor.
The daemon verifies every original grant's journal receipts, profile pins,
clock bounds, and raw files before restoring closed station time. The restarted
daemon can then enter a fresh loopback plan and retain frontier witnesses from
its own successor grants. The optional [checkpoint mode](native-working-state.md#confirmed-checkpoints-and-unknown-input)
also supports interrupted plans. It withholds unknown captured input from
grants beyond the selected checkpoint. Provisional DSP uses single-grant
descriptors.

The regional descriptor can opt into verified station handoff with
`"verified_capture_handoff_wait_millis": 4300`. The range is 1 to 5,000 ms from
the recorded grant cut. Stations with a declared physical triplet on a selected
route with successors can use this option. A station with a configured standby
follows the scoped reset. The journal header lists the eligible stations.

The station owner holds up to 12 verified successor packets until it can pair
every selected channel with its latest admitted packet from the preceding grant.
The original manifests, transport sessions, and sample and receipt clocks stay
bound to their captures. Complete evidence allows the native chain to carry its
history across the cut. Missing, late, mismatched or discontinuous evidence
triggers a scoped reset; independently fenced packets are withheld. `station_grant_handoff`
records the result and the original proof bindings. Native assembly deadlines
and product expiry keep using the ordinary processing clock throughout. This
option verifies recorded sample adjacency in the loopback development mode.

A registered qualified-count lane can carry its filter and first-sample anchor
when its source is in the proved triplet and its next conditioned sample is
exactly adjacent to the last sample it processed. The count frame retains the
original session and capture binding. Missing proof, a sample-time difference,
or a changed count basis uses the existing reset behavior.

An operator can publish already pinned profile bytes while the daemon runs.
The successor entry includes a `deferred` registration for its wait and storage limits.

```json
{
  "profiles": [{"path": "ABSOLUTE_NEXT_PROFILE", "sha256": "NEXT_SHA256"}],
  "deferred": {
    "run_directory": "ABSOLUTE_NEXT_RUN_DIRECTORY",
    "wait_millis": 10000,
    "max_records": 100,
    "stop_free_bytes": 8388608
  }
}
```

The daemon registers the profile hashes, fresh directory, and storage limits
before contact. The wait begins at the scoped cut from the preceding grant and
can last up to 60 seconds. Publish each profile by atomic rename to its pinned
path. Once every file arrives, the daemon verifies the bytes, original provider
and subscriptions, and exact registered storage limits before reserving a
directory. The journal records the wait and admission clocks. Other routes
keep processing. Changed files, a deadline, and
operator stop can leave the successor unstarted. A checkpoint pins the same
registered roots even when their profile files have yet to arrive.

### Sign new profile pins during a run

For a deferred successor whose profile hashes are unknown at startup, reserve a
fresh directory, storage limits, exact profile count, and Ed25519 public key
in the descriptor. Omit the successor's `profiles` field.

```json
{
  "deferred": {
    "run_directory": "ABSOLUTE_NEXT_RUN_DIRECTORY",
    "wait_millis": 10000,
    "max_records": 100,
    "stop_free_bytes": 8388608,
    "authorization": {
      "path": "ABSOLUTE_AUTHORIZATION_JSON",
      "public_key_hex": "ED25519_PUBLIC_KEY_HEX",
      "profile_count": 1
    }
  }
}
```

Generate a dedicated key with
`eewctl --json development-signing-key --output capture-authority.pkcs8`.
Use its `public_key_hex` in the descriptor. When the original profile files are
available, publish the authorization with the same private key. Supply
`--profile` once per profile, in order. Ordinal 1 is the first successor.

```text
eewctl development-capture-grant --descriptor regional.json --connection archive --ordinal 1 --profile next.toml --signing-key capture-authority.pkcs8 --output ABSOLUTE_AUTHORIZATION_JSON
```

The command hashes the exact descriptor and profile bytes and publishes a new
authorization file atomically. The daemon verifies the signature, descriptor
hash, connection, ordinal, and profile count. It then applies the same
provider, subscriptions, terms, fresh-directory, and storage checks as for other
successors. The scope is the descriptor's registered loopback route and slot.
The profile count draws from the descriptor's existing 128-profile limit.

The successor retains the exact signed file as
`capture-grant-authorization.json`. Its SHA-256 appears in the admission
journal entry and `start.json`. Closed recovery checks the signed file and
retained profile bytes against the complete journal. Checkpoint recovery
checks the admission digest in the confirmed prefix when it is present and
keeps later captures outside the restored frontier. Both recoveries read the
retained files after the original publication path becomes unavailable.

## Retained output and scope

Every connection writes immutable `start.json`, `regional-config.json`, original
`station-profile-N.toml`, `raw/` objects and `connection-result.json` in its new
run directory. The first connection additionally retains original
`metadata-N.xml`, `regional.jsonl` and `result.json`. The journal contains original
capture events, scoped refusals/resets, admitted normalization summaries, native
products and finalization. New start/result identities are
`eew.development-regional.start/1` and `eew.development-regional.result/1`.

The pooled acquisition summary is `eew.seedlink.capture.summary/4` with execution
mode `development_regional_provider`. Its `durable_resume_sequences` maps wire
station IDs to durable cursors; the legacy scalar is null. Nonzero
`unrouted_captured_frames` and `retained_unproved_overlap_frames` count retained
input. Old empty/zero fields remain omitted in legacy summary serialization.
Connection results retain observed received/captured/overlap/excluded counters,
including on acquisition error, and reconcile durable counts by read-back.

The regional result distinguishes connection-local failures from a global
`authority_failure`, station counters/runtime summaries and journal outcome.
Use the connection's capture accounting for received, excluded and independently
verified raw inputs. The station's `maximum_receipt_to_verified_dispatch_nanos`
is the longest observed interval from original receipt through verified dispatch
among its dequeued, reverified captures. This host-clock interval includes raw
capture and verification ahead of the station queue. The station's
`journal_admitted_assembly_dispositions` counts accepted pending, late,
duplicate and outside-triplet outcomes for its working-state input rows.
Queue drops and stale-generation withholding remain separately counted. The
stage-specific fields appear after the corresponding observations. For earlier
results, subtract `queue_residence_nanos` from `receipt_to_processing_nanos`
within one retained station delivery row. Use that row's
`input_observation.disposition` when present.

`stopped` describes a successfully recorded finite stop, including exhausted
transport retries with explicit unknown disconnect loss. `failed` describes an
application, persistence, authority or drain failure. Missing result or journal
finalization means incomplete evidence. Run start, journal and result bind the
original descriptor; native scientific producer configuration identities remain.

The default path is a finite development consumer, without continuous retirement, restart
reconstruction, automatic failover, source association, policy, delivery or live
client integration. Receipt UTC remains `unqualified_host_utc`; data age,
complete exposure, continuous operation and operational qualification are false.
Historical sample UTC does not turn a real provider run into synthetic input.
Retention remains operator-owned, with no automatic deletion, upload or public
redistribution authority.

The separate explicit [native working-state option](native-working-state.md)
retires closed superseded metadata groups and preserves finalized progress across
loss resets. Fresh selected runs emit v2 execution records. Its explicit pinned
finalized-predecessor option initializes a cold native successor and emits v4,
retaining bounded original raw witnesses across quiet runs. Provider setup
waits for complete predecessor verification. Five seconds without progress
returns an unknown startup outcome, and the worker holds any checkpoint lease
until its read finishes. The additional `--regional-checkpoint` option emits
v5 execution records and writes confirmed
journal-prefix checkpoints. It restores confirmed frontiers into cold science
and explicitly withholds captured input whose prior outcome is unknown; it does
not replay an interrupted tail. Final restart results require a complete raw
witness scan. If witness verification stalls for five seconds, the run records
an unknown outcome and the worker keeps its storage leases until it returns.
Recovery can still verify the last confirmed journal-prefix checkpoint. The
default v1 path above remains.

## Optional provisional DSP

Add `--regional-shadow-dsp` to a fresh `--development-regional` run to compute
station DSP from once-stamped input while raw capture is pending. This uses the
same /5 DSP configuration, exact selected connection and pinned metadata as the
durable station path. It is incompatible with checkpoint and predecessor modes.
The validated capture channel capacity bounds pending raw intake per connection.
With more than one slot, the reader can admit additional exact packets while
the ordered raw writer is busy. A one-slot connection waits for each
acknowledgement. Native station products and durable resume depend on verified
capture.

The multi-slot capture summary reports the selected limit, peak pending count
and maximum wait to an observed persistence outcome. The capture journal
records when finite slot or storage reservations pause intake, with the pending
count, bytes and oldest local monotonic age.

The immutable start records and journal headers identify the selected /2
shadow policy, diagnostic location, and pending intake limit by connection.
Join provisional input observations to capture outcomes using the planned
record ID and manifest hash. The payload hash identifies the original bytes
when a transport identity is reused. Pending means the bounded intake accepted
the offer in memory. Committed includes the actual matching receipt. Failed
distinguishes input refused before any offer from staged input refused before
it was written. Both outcomes omit a receipt. Outcome unknown means the
connector lacks confirmation, including after the acknowledgement deadline.
Missing finalization or an unmatched pending observation leaves the outcome
unresolved. A later committed receipt retains the provisional classification
of any earlier frames.

Each shadow station has a bounded queue, with a shared queued-payload budget and
two DSP workers. Queue overflow, queue residence over 250 ms, selected delivery
loss and unverifiable capture outcomes invalidate that station's generation.
The worker discards stale-generation results and resets signal history while
preserving closed sample progress. Diagnostics include processing and
acknowledgement observations from the local monotonic clock. The separate
diagnostic journal has its own bounded queue and storage limits. Its failure is
visible in the shadow summary. A shared clock or raw integrity failure can
invalidate the whole run. No provisional output can issue warnings or drive
protective action.

## Segmented diagnostics

For a fresh run, `--regional-journal-segment-bytes 8388608` selects immutable
numbered journals with an 8 MiB data-file ceiling. Choose a ceiling between
8 KiB and 56 MiB. The run's immutable start records identify the layout in
the primary run directory. The native journal uses `regional.journal`.
When shadow DSP is selected, it uses its own `shadow-dsp.journal`.

For lossless compression of the primary verified journal, set
`"verified_journal_encoding": "gzip"` in the descriptor and supply
`--regional-journal-segment-bytes`. The default encoding is `jsonl`.
Each `segment-NNNNNNNN.jsonl.gz` contains standard concatenated gzip members.
A multi-member gzip reader (for example, Python's `gzip.open`) returns the
original event lines followed by the segment seal. The terminal file remains
`finalization.jsonl`. The separate shadow, source and grid journals keep
their declared formats.

The /2 segment seal and receipt identify the stored event bytes and the exact
decoded JSONL byte count and SHA-256, including newlines. The file digest covers
the stored seal as well. The journal writer compresses each new member
at level 3. The segment and aggregate storage limits apply to stored bytes. Each decoded
line is at most 8 MiB and the primary run admits at most 256 MiB of decoded
data events. A /3 checkpoint verifies the compressed segment prefix before
restoring native progress. Earlier stream and plain segment checkpoints remain
readable. A successor may select its own output encoding.

Each journal keeps the 64 MiB aggregate byte ceiling and reserves up to 8 MiB
for a separate `finalization.jsonl`. The data-file count is capped at 63.
The writer checks the existing free-space floor with space reserved for the
terminal record. Queue pressure, exhausted space, an oversized event or an
unconfirmed write remain visible as a failure or unknown suffix. The terminal
record has a reserved queue slot and records the confirmed prefix and any
observed drops. The daemon retains the ordinary run-level `result.json`.
When the writer dequeues events, its journal summary includes
`journal.peak_event_queue_age_nanos`. This host-monotonic duration covers
queue admission through dequeue. Storage I/O for that event follows dequeue.

A `segment_seal` records ordinal, event count, byte length and SHA-256 of the
exact JSONL event bytes that precede it. Completed files are promoted
individually. Readers can verify those files after an interruption even when
the run's finalization is missing. With `--regional-checkpoint`, the primary
checkpoint pins complete segments and a successor can consume that prefix.
See [Confirmed checkpoints and unknown input](native-working-state.md#confirmed-checkpoints-and-unknown-input).
Segmentation leaves the authorized provider duration, capture limits, and
storage stop floor in force.

### Compact primary journal

Set `"verified_journal_encoding": "gzip_compact"` with
`--regional-checkpoint`, `--regional-journal-segment-bytes` and
`verified_journal_maximum_epochs`. The compact segment /3 format retains
station-motion orientation and waveform-health evidence once when its embedded
and top-level values have identical JSON bytes. The daemon reconstructs the
original event before passing it to checkpoint and finalized-journal readers.

A gzip decoder exposes the stored rows. The zero-based
`compact_station_motion_indices` array selects entries in `products`.
Restore each selected product's `payload.orientation_summary` from
`input_frame_summary.component_coherence.orientation_window` within its payload.
Restore `payload.waveform_health` from that window's
`resampling_window.correction_window.health_assessed_window`. Then remove the
storage index from the row. Segment seals bind compressed bytes,
`decoded_events` and `restored_events` separately. Both event digests include
the trailing newlines. The daemon checks these identities during recovery.
The 64 MiB stored quota and terminal reserve apply. Each event is bounded by
8 MiB, with aggregate limits of 256 MiB of decoded stored data and 512 MiB of
restored event data. Compact checkpoints use /5. Earlier gzip, plain segment
and unsegmented checkpoints remain readable.

Select `"verified_journal_encoding": "gzip_compact_epoch"` to budget each
sealed epoch separately. The writer keeps the same segment format and
terminal reserve. It seals the current epoch before the next event would
cross its stored, decoded, restored or segment-count limit. Data in each
epoch shares a 56 MiB allowance with its manifest, with 64 KiB reserved
for the manifest. Decoded and restored limits are 256 and 512 MiB per epoch.
The configured epoch count bounds total retained data. Filesystem free-space
checks apply throughout the run.

This mode writes journal layout /3 and checkpoint /6. A sealed epoch may
contain 1 to 63 segments. Ordinals and exact byte identities continue
through every epoch. The reader verifies each epoch's budgets and the
manifest chain before accepting checkpoint progress. Station processors and
their clocks continue through journal rotation.

### Rollover of the primary gzip journal

With gzip segmentation and `--regional-checkpoint`, the descriptor may set
`verified_journal_maximum_epochs` to an integer from 2 through 16. This lets one
finite capture continue across the 63-file limit of a single directory.
`regional.journal/epoch-0000` holds the first group. Before writing the first
event in the next group, the writer durably promotes the previous group's
`manifest.json`. Each manifest pins all 63 sealed files and the preceding
manifest. Segment ordinals and event ordinals continue across directories.
The station processors, capture writer and host clock continue in the same run.

Checkpoint /4 pins the completed manifests and the current group's sealed
segments. Recovery reads every referenced manifest and verifies every stored
and decoded segment before accepting a station frontier. The terminal record
reports the total data segment count, stored data bytes and manifest bytes.
In the result, `journal.segments.completed_epochs` lists the sealed manifest
identities and `completed_segments` lists the final group's segments.
The 64 MiB stored quota includes manifest storage and the terminal reserve.
The 256 MiB decoded-event bound, provider record and duration limits, free-space
floor and unknown-suffix rules apply throughout the run.

## Signed regional decision observation

A separate `eewd --serve --regional-observed-policy DIRECTORY DECLARATION_SHA256
--development-signing-key KEY --endpoint LOCAL_ENDPOINT` follows acknowledged
cuts from a private regional observed-policy directory. Pin the SHA-256 of
`declaration.json` after the producing daemon creates it. The relay validates
the contiguous original cuts and their referenced immutable content before
admitting them to the signed local stream. For observed policy declaration /2,
retain the `decisions` directory with the publication. The relay verifies the
registration, durable acknowledgement and exact ledger commit at startup and
whenever a cut advances the acknowledged head. A missing or different object
prevents the relay from publishing that cut. During startup, the endpoint
accepts local connections while the relay verifies the existing prefix. The
first signed snapshot follows verification and carries the latest verified cut.

After an interrupted producer, the relay can recover the last complete cut.
Use `eewctl decision inspect` on the stopped `decisions` directory with the
registration digest, sequence and commit digest pinned by that signed cut.
The inspection reports the latest durable acknowledgement and the independently
verified ledger head. A later ledger commit may lack an acknowledgement. A later
acknowledged revision may still lack a complete cut. Only complete verified
cuts enter the signed stream. The original lease clocks stay attached to
their recorded revisions.

To retire the published state of a stopped producer, start a new scoped
observed-policy run with its own storage and add
`--regional-policy-predecessor DIRECTORY DECLARATION_SHA256 CUT CUT_SHA256`.
Pin the last complete cut in the predecessor's /2 publication. A cut that has
already confirmed closure or loss is ineligible. The startup verifies the
original cut prefix, copies the acknowledged ledger through the pinned cut, and
recovers that state using the new host clock. Published active decisions receive
a terminal clock-epoch expiry with their original identity and evidence. The
original files retain any later unpublished state. The new run owns a distinct
decision authority. The original run directory records one immutable
retirement digest beside its policy directory after the successor starts. Keep
that digest with the original run. Repeat or concurrent startup can only
register the first retirement for that predecessor. Once it is registered,
the original relay requires the retirement option to serve that declaration.

Use the original relay declaration and signing key, and add
`--regional-policy-retirement SUCCESSOR_DIRECTORY RECOVERY_SHA256` to that relay
to expose the terminal predecessor cut. The successor directory is the new
run's private `regional-observed-policy` directory. Pin its
`clock-recovery.json`, which the relay verifies against both declarations and
the recovered ledger and the registered retirement digest before signing.
A resumed observer can authenticate the next cut under its original declaration. To observe the new authority, use
the new declaration with the ordinary relay command.

For newly produced /2 clock retirements, the terminal cut also signs the
successor declaration. Start its ordinary relay at a local endpoint selected
by the operator. Add `--follow-regional-successor SUCCESSOR_ENDPOINT` to
`eewctl decision receive-shadow` on the predecessor endpoint. Use the same
pinned signer for both relays and allow at least two sessions and two updates.
The receiver first adopts the terminal retirement cut, then authenticates the
signed successor declaration and a distinct decision authority in a fresh
session. Earlier /1 retirements keep their original signed cut. Following
consumes one handoff per invocation. The transcript records the two scopes
and can be reverified after an interruption. Resume at the successor endpoint
after the transcript has adopted the new declaration.

Use `eewctl decision receive-shadow --endpoint LOCAL_ENDPOINT --trusted-key
PUBLIC_KEY_HEX --output NEW_TRANSCRIPT.jsonl` from an independent process.
Set `--maximum-updates` to observe advancing cuts after the initial snapshot.
The receiver records the original acknowledged decision records, the ledger
head, degraded scope and signed wire bytes. The relay signs a final
disposition when an original cut confirms upstream closure or loss. If the
stream is interrupted before a terminal cut, finalization remains
unconfirmed. A new session can recover the last acknowledged cut from
storage under a fresh challenge. An ongoing receiver keeps cut order across
relay restarts for the same declaration. A slow receiver may reconnect to
the latest cut after its bounded queue falls behind. The recorded view
carries original producer clocks and unqualified local transport clocks.
Warning and protective-action capability remain disabled.

To resume after the observer process exits, retain its closed transcript
and record the complete file's SHA-256. Start a new observer with
`--resume-from PRIOR_TRANSCRIPT.jsonl --resume-sha256 PRIOR_TRANSCRIPT_SHA256`
and a new output path. It restores the last adopted cut for the same signer
and regional declaration, then authenticates a fresh session. It refuses a
lower cut or conflicting content at the restored ordinal.

For an interrupted regional observer, retain the exact SHA-256 of the complete
file bytes and add `--recover-interrupted` to those resume options. The receiver
rechecks complete signed frames under the pinned public key and the original
session challenges and receipt clocks. It withholds a final partial row and
reports its byte count. Resume uses the last authenticated regional cut and
the same declaration. The earlier transcript stays intact, closure remains
unconfirmed, and the original decisions keep their recorded lease clocks.

The relay serves up to four local signed receivers. A receiver's disconnect
releases its slot even while the producer is quiet.

For read-only inspection in the reference console, set `EEW_BACKEND_ENDPOINT`
to the relay's local endpoint and run `eew-console --trusted-backend-key
PUBLIC_KEY_HEX`. Local decision details retain the recorded actions and
indicate whether the final cut confirmed upstream closure or loss.

## Rolling local successors

`eewd --development-regional DESCRIPTOR --regional-rolling ROLLING.json` runs one
finite regional run after another (ADR-0116). When a run stops at its own bounds,
the next run starts from it as a pinned, finalized predecessor. With
`--regional-working-state` the station frontiers carry over; without it each run
starts cold. Each successor gets freshly written profiles that differ from the
base only in their run directory.

```json
{
  "root": "D:/ShakeMon/rolling",
  "public_source_terms": ["earthscope-public-seedlink"],
  "retained_runs": 3,
  "failure_backoff_millis": 30000
}
```

Only profiles whose recorded `source_terms_id` appears in
`public_source_terms` may roll. The list is the operator's declaration that
those terms allow unattended public use; the daemon never infers it. Signed
capture successors in the descriptor are refused. The base profiles need an
absolute data directory.

Everything lives under `root`. Each run has its own `runs/NNNNNN` folder with
its descriptor, profiles, capture and journal. The run's result is written as
`rolling-result.json` in the first connection's run directory, where predecessor
recovery reads it. Finished runs are kept as a ring of `retained_runs` (at least
two, so the current predecessor always survives); older run folders are deleted
whole, oldest first. `rolling-ledger.jsonl` records every start, predecessor
pin, finish, deletion with its result hash and size, and supervisor stop, and is
synced before the next step.

A run that fails is never pinned: after `failure_backoff_millis` the next run
starts cold. An authority failure or a refused run stops the supervisor. On
restart the supervisor continues the sequence from the ledger and pins the last
run only if it finished cleanly and its result is unchanged.

Within one running rolling supervisor, clean finite run boundaries
(`RegisteredRecordLimit`, `DurationLimit`, `FrameLimit`, or `IngressLimit` with
zero excluded frames and identical session configuration) use in-process
persistent SeedLink session carryover and warm station handover (ADR-0119).
Each run still keeps its own capture directory, finite caps, sealed journals,
and verified `closed_progress_witnesses` on disk, while carrying the live
SeedLink TLS session, warmed response/filter/motion/detector runtimes, live
waveform history, and display ratio trackers across the boundary so connected
consoles avoid reconnect refusals, cold warmup blackouts, and transient
"Stopped" states. When warm handover succeeds, the successor journal records
`signal_history_restored: true` and `warm_handover_policy: "contiguous_in_process_v1"`,
and `result.json` records `verified_station_motion.motion_state_restored: true`
and `warm_handover_stations`. Any process restart, failure, shutdown, or
configuration mismatch falls back cleanly to a cold start from disk pins.
Served regional runs use a 30-second bounded shutdown drain timeout so
44-station rosters finalize cleanly on Windows NTFS.

Add `--serve --regional-station-monitor` to serve the console across the
runs. The first run's station monitor, regional source, direct-motion and site
decision views attach before serving starts. Each successor's views replace
them at a new stream epoch in the same service, so a connected console receives
a fresh snapshot rather than the finished run's state. A successor whose views
fail to start or attach leaves the finished run's last state in place and is
logged. `--regional-station-view` cannot be combined with rolling. The Windows
launcher starts this rolling setup via `--prepare-installed-live` and
`--installed-live`. Live regional runs synchronize an in-process SNTPv4 clock
offset automatically (without altering the OS clock, falling back to host time
if unreachable, and keeping prospective latency unqualified).

### Default live region setup

`eewd --prepare-live-region southern-california --live-root DIR` writes the
default live setup for a region (ADR-0115). It sends one bounded HTTPS request
to EarthScope's FDSN station service for the 45 CI stations that streamed in
real time inside the region on 2026-12-01 (HN channels, blank location,
response level). It admits the document with the EarthScope StationXML profile
and keeps only stations with all three HN components; the first run kept 44
and left out PASC. Under `DIR/base` it writes the pinned `stations.xml`, one
profile per station (SeedLink 4 over TLS to `rtserve.earthscope.org:18500`,
5-minute runs, three reconnect attempts, the development caps), a 25 × 31 cell
shaking grid at 0.2° and an experimental PGA site policy (issue 0.39 m/s²,
retain 0.30 m/s², 10 s lease, unselected), and `regional.json`. `DIR/rolling.json`
keeps 12 runs and follows the saved site. Start the daemon with `--serve
--development-regional DIR/base/regional.json --regional-rolling DIR/rolling.json
--regional-station-monitor --regional-working-state --regional-station-motion
--regional-journal-segment-bytes 8388608 --site-registry SITES`.

Installed rolling runs use rotating gzip journal segments (`--regional-journal-segment-bytes 8388608`
with checkpointing), delay-search response equalization `/7` across all 44
default CI stations (ADR-0118), automatic SNTP clock offset handling, and
in-process persistent SeedLink + warm rolling handover (ADR-0119). Continuous
runtime, alert accuracy, and prospective warning latency remain experimental
and unqualified.

### Following the saved site

With `"follow_saved_site": true` in the rolling configuration and a serving
daemon with `--site-registry`, each run evaluates the user's saved site
(ADR-0117). The saved site is the most recently updated active site kept in
the local registry file; a session-only site is never written to disk. At each
run start the supervisor copies the base descriptor's `verified_observed_policy`
file, replaces its `site` with that saved site, writes it as
`observed-policy.json` in the run folder and pins its SHA-256 in the run's
descriptor. With no saved site, or one bound to a different decision profile,
the run has no site policy and the console keeps saying alerts are not running.

The daemon reads the registry once a second. When the saved site changes, the
current run stops cleanly and its successor pins the new site, but never sooner
than `minimum_site_rotation_millis` (default 60000, between 1000 and 3600000)
after the run started, so repeated edits cannot burst reconnects. The ledger
records each run's pinned site as identity, revision and policy digest, and
each rotation as a `site_rotation` row; coordinates stay in the run folder and
are deleted with it by the retention ring. Following needs `--serve`; without
it the supervisor refuses to start.
