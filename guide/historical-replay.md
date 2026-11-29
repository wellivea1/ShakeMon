# Historical replay

[Guides](README.md) · [Station-motion reference](reference/station-motion.md)

Use historical replay when the waveforms and matching metadata are already
available on your machine under terms that permit this use. ShakeMon verifies
the session's declared inputs before replacing the active session.

The repository does not contain a general provider waveform corpus.
External phase references, when supplied, remain separate from picks produced
by the system.

## Open a local session

Start the service as described in [your first run](getting-started.md). Open
**Details** on the watch map or **Tools** in an expanded workspace, then choose
**Open recording…**. Enter the local descriptor path and choose **Open recording**.
The current session stays visible during verification and remains open if the
backend rejects the archive.

You can also open a descriptor when launching the console:

```sh
cargo run -p eew-console -- --session "ABSOLUTE_PATH_TO_SESSION_JSON"
```

Replace the quoted placeholder with the complete path to your descriptor.
The console asks the backend to verify and open it; the window does not become
a second reader or scientific authority.

## Choose a descriptor version

A newer descriptor adds explicit capabilities. It does not silently enable them
or reinterpret older inputs.

| Schema | Added capability |
| --- | --- |
| 1–2 | Original waveform sessions; schema 2 remains the default |
| 3 | SHA-256-pinned external STP phase references |
| 4 | Optional external-reference source fitting |
| 5 | Explicit compensated development station processing |
| 6 | Per-file metadata source URLs, system-source and station-motion development options |

### Reviewed JMA station intensities

A schema-6 session can include one SHA-256-pinned file of kind `reviewed_jma_intensities` alongside its `external_reference`. The JSON file uses `eew.reference.jma-station-intensities/1`. Its `catalog_event_id` must match the reviewed event. It carries the original bulletin and station-epoch SHA-256 values and up to 8,192 unique station reports. Each report supplies a seven-digit station code, name, latitude, longitude and original JMA intensity class. [Bulletin fields and supported classes](../crates/eew-products/src/jma_bulletin.rs)

In **Map**, choose **View final JMA bulletin** to move to the end of the historical replay. The map fits the reporting stations and the reviewed epicentre. The colour key uses the JMA scale. Click a station or enter its code in the inspector to read its class and coordinates. Rewinding before the end removes the retrospective layer. This presentation has no assumed live availability times for the station reports.

### Archived agency origin inspection

If your permitted local archive has an original USGS ComCat FDSN event GeoJSON
detail and its discovery receipt, inspect the archived origin metadata offline:

```sh
cargo run -p eewctl -- --json provider agency-event \
  --comcat-detail "ABSOLUTE_PATH_TO_DETAIL" \
  --discovery-receipt "ABSOLUTE_PATH_TO_DISCOVERY_JSON"
```

The discovery JSON is an array of retrieval entries. The matching entry carries
the original filename, requested and final USGS FDSN event query URL, HTTP status,
size, SHA-256, and UTC retrieval timestamp. The URLs must identify the FDSN
event query for the reported ComCat event. The inspector checks the retained
bytes against the local record. Archive use and distribution rights are
determined separately.

The result labels each source/code/update-time revision as retrospective agency
reference evidence. It preserves agency event identifiers and keeps the catalog
origin, reported origin, catalog update, product update, and retrieval clocks
distinct. Separate agency issue and effective times are unavailable from this
origin metadata. The command leaves replay and alert state untouched.

Add `--shakemap-stationlist "ABSOLUTE_PATH_TO_STATIONLIST_JSON"` to inspect a
retained station list alongside its event detail. The original bytes must match
the content length and SHA-256 of a unique ShakeMap revision in the retained
detail, and the station list must identify the same event. The inspection counts
macroseismic rows and identifies their PGA and PGV summaries that match values
derived from reported intensity. Measured instrumental amplitudes require
separate admission, even when the list contains rows of other types.

### Archived GlobalQuake input inspection

Use a pinned historical session to check the station routing boundary for the
archived GlobalQuake baseline.

```sh
cargo run -p eewctl -- --json replay globalquake-input --session "ABSOLUTE_PATH_TO_SESSION_JSON"
```

The command verifies the session's original file hashes and reads the waveform
records through the historical backend. It reports full channel identities,
sample-time bounds, and available StationXML epoch digests. Record bounds
include the full original packets that intersect the session.

The [archived reader](https://github.com/xspanger3770/GlobalQuake/blob/c96985c86d5fb10c05d46054b0efc27d9cab7f53/GlobalQuakeCore/src/main/java/globalquake/core/seedlink/SeedlinkNetworksReader.java)
routes by network and station, so multiple channel or location choices sharing
that pair are reported as collisions. Select a shared single-channel roster
explicitly before a matched run. This inspection uses historical sample UTC.
Actual archived receiver admission, availability clocks and scientific outcomes
require a separately recorded matched execution. Compare the receipt, decision and display boundaries separately when testing the map and its alert card. [GlobalQuake comparison and acceptance](operator-parity.md)

### External phase references

Historical-session schema 3 additionally accepts SHA-256-pinned
`external_stp_phases` file references. The bounded Rust reader retains original
provider rows, detailed phase/quality and exact phase-header origin plus decimal
offset. The archive resolves each observation against admitted StationXML epochs
and retains missing/ambiguous epoch and out-of-session refusals. External phase
sources can have metadata support independently of the waveform channel list.
Provider phase-row coordinates do not supply station geometry. These retrospective
references establish neither system picking nor receipt/availability timing.
Waveform-only schemas 1 and 2 remain readable and schema 2 remains the default.

### Development station processing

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

Physical station processing consumes the intersected canonical valid suffix.
Invalid intervals clear local detector/refinement history while preserving
excluded-sample accounting. The /3 station adapter carries admitted timestamp
precision across consecutive windows only when upstream state is continuous
and the processing basis is unchanged; candidate and pick times retain the
source frame's reported phase. A separate qualified count-domain vertical frame
also feeds an unselected recursive STA/LTA adapter.

### Metadata retrieval provenance

Each `station_metadata` file may declare its own `metadata_source_url` in
schema 6, preserving distinct StationXML retrieval provenance in a multi-station
session. An omitted file URL uses the existing session URL; an explicit invalid
URL is refused rather than replaced by that fallback. Other file kinds and
schemas 1–5 reject this override.

Schema 6 also accepts an optional session-wide `metadata_parser_identity`.
For EarthScope StationXML with an IRIS namespace declaration and a station
`iris:alternateNetworkCodes` annotation, set it to
`stationxml-rs/0.2.4+eew-preflight/5`. This profile uses the existing provider
timestamp and count-unit conventions. The annotation stays in the original
hashed document and does not provide waveform identity, units, orientation or
response data. Omit the selection to use the legacy admission profile.

For an original document declaring `ISO-8859-1` whose bytes are entirely
7-bit ASCII, select `stationxml-rs/0.2.4+eew-preflight/6`. The waveform
normalization and assembly commands select the same profile with
`--stationxml-admission provider-ascii-latin1-v6`. The reader checks the
declaration and parses the original bytes in place. High-bit bytes under
this declaration are refused. Snapshot, epoch and retained response
identities keep the original metadata provenance.

### Explicit Nyquist-regularized processing

A schema-6 descriptor may set
`"station_processing": "nyquist_regularized_v6_development"` for the
six-zero/eleven-pole velocity response family with exactly two origin zeros.
It uses the existing causal /6 response limits, expected-stream registry,
complete triplet coverage, and sample-derived replay clock. Publishable
station motion uses the same explicit profile. The setting supports
experimental detection, station motion, and optional post-event review.
The historical system source, local magnitude, MMI, direct nowcast, motion
envelope, and site-policy modes retain their compensated /5 prerequisites.

The detection summary reports the selected profile and pipeline hash. The
historical descriptor continues to pin the original waveform and metadata
bytes. This replay provides modeled sample-clock availability and unselected
scientific products.

### Explicit RPV phase-slope experiment

For the registered CI.RPV..HH{E,N,Z} velocity triplet, set
`"station_processing": "rpv_phase_slope_development"` on a schema-6
historical-scientific descriptor. Include the original waveform files,
EarthScope StationXML and complete expected-stream registry with their existing
hashes, channel epochs and timing basis. Set `"station_motion_development": {}`
for finite-window PGV and converted PGA. The service checks the exact registered
response and epoch on each component before correction. A descriptor selecting
another triplet is refused. Missing or incompatible physical support withholds
the derived values.

The selection is experimental and available only in historical replay. It uses
the historical sample clock, an unselected detector and the existing response
acceptance limits and motion lease. Warning capability is disabled. Omit
`station_processing` to use legacy processing.

### Explicit PDR fixed-response experiment

For the registered CI.PDR..HH{E,N,Z} velocity triplet, set
`"station_processing": "pdr_fixed_development"` on a schema-6
historical-scientific descriptor. Use the original SCEDC StationXML with the
`stationxml-rs/0.2.4+eew-preflight/6` parser identity and the exact expected-stream
registry. Add one `pdr_response_sos` and one `pdr_response_fir` file reference
with the original coefficient file hashes. The service checks both against the
registered original bytes before starting replay. The coefficients stay with
the permitted local recording.

Set `"station_motion_development": {}` for finite-window PGV and converted
PGA. The correction applies to the registered channel epochs and response on
the 100 Hz input grid. The replay exposes original sample times, modeled
availability and the separate signal delays. This profile is experimental and
supports historical station motion only.

### Joint LAF and PDR station motion

For a schema-6 historical-scientific replay of the registered CI.LAF..HH and
CI.PDR..HH triplets together, set
`"station_processing": "laf_pdr_joint_development"`. Declare the six required
streams and their original channel epochs in the expected-stream registry.
Reference the original SCEDC StationXML once with the preflight/6 parser and
include both registered PDR coefficient files. Set
`"station_motion_development": {}` to request finite-window motion.

One historical replay clock releases each station when its own complete records
support the window. LAF uses its /6 correction and unselected detector. PDR uses
its fixed correction for motion only. Each observation retains its station's
configuration and original response lineage. The joint experiment enables no
source fitting, post-event review, or warning.

### Long original records

A schema-6 `expected_stream_registry` may declare
`"maximum_windows_per_record": 192` for long original waveform records.
This bound counts one-second component windows occupied by one record and
accepts 1 through 256. Omission keeps the standard 64-window limit. The
bound does not change clock precision, sample rate or physical profile.
Records above the selected bound refuse the scientific replay before adoption.

## Add only the products you need

| Goal | Reference |
| --- | --- |
| Fit separate external-reference or system-pick source tracks | [Source models](reference/source-models.md) |
| Inspect physical station peaks or development MMI | [Station motion](reference/station-motion.md) |
| Add a local direct-motion envelope or post-event station review | [Station motion](reference/station-motion.md) |
| Inspect source ground-motion or MMI scenarios | [Source models](reference/source-models.md) |
| Retain private sites and replay state across restart | [Local service and recovery](reference/local-service.md) |

These paths keep their own identities, configuration and input basis.
A source estimate does not fill a missing observed-motion value.

## Playback and seeking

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

## Preparation and memory limits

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

## Read results on their original basis

Historical archive playback exposes complete records no earlier than their
decoded end. It does not supply live transport-latency evidence. Original counts,
metadata epochs, clocks, processing profiles and product identities remain
inspectable.

A candidate or pick is not an associated earthquake. Model sensitivity is not
calibrated uncertainty. See [reading the data](reading-the-data.md) before
interpreting arrival bands, intensity or development policy previews.
