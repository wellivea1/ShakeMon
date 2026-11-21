# Retained event and decision ledgers

[Guides](../README.md) · [Local service and recovery](local-service.md)

These are advanced bookkeeping and integrity tools. They retain and inspect
revisioned records; they do not provide a scientific earthquake decision or
deliver an alert. Most app users can start with ordinary replay instead.

## Choose the right operation

| Operation | What it does |
| --- | --- |
| `inspect` | Replays stopped storage against independently retained registration/head anchors |
| `decision verify-content` | Checks the bytes named by recorded content hashes |
| `decision verify-events` | Resolves exact referenced event revisions against separately anchored history |
| `continue` | Seals an old journal and starts a bounded successor without deleting history |

Use private, locally trusted storage. Replace the uppercase path/hash placeholders
in examples with your own values. A new root must be absent and its parent must
exist. Stop the relevant owner before inspection or continuation.

**Keep registration and acknowledged-head anchors separately.** A digest found
only inside the storage being checked is not an independent recovery anchor.

## Retain event lifecycle state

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

### Try a synthetic event lifecycle

To try one project-authored bookkeeping birth with a two-second lease, use a
new absent root whose parent exists, then launch the console separately:

```sh
cargo run -p eewd -- --serve --lifecycle-root PRIVATE_NEW_DEMO_ROOT --lifecycle-demo
cargo run -p eew-console
```

The explicit demo refuses existing roots and predecessor chains. Its record
expires in the background without a connected UI and remains visible on reconnect.
It uses synthetic/fault evidence with no waveform or scientific source. Restart
the same root without `--lifecycle-demo` to retain its history without adding a birth.

## Retain decision bookkeeping

To retain separate local-decision bookkeeping, add `--decision-root PRIVATE_ROOT`
to `eewd --serve`. Its root must be separate from event roots and predecessors,
with an existing parent. Existing unregistered directories are refused. The decision
ledger is bounded at 4,096 commits / 1 GiB; control records have separate bounds.
Capacity exhaustion is explicit; use the continuation procedure below when a
journal needs a successor.
The offline daemon retains synthetic/fault evidence and enables no scientific
policy, notification or protective action.

### Try a synthetic decision

For one project-authored decision with a two-second lease, choose a new absent
root and preserve the structured startup output outside that root:

```sh
cargo run -p eewd -- --serve --decision-root PRIVATE_NEW_DECISION_ROOT --decision-demo
```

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

```sh
cargo run -p eewctl -- decision inspect --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --json
```

### Read the inspection result

This clock-free command reports recorded decisions, provenance references,
acknowledged/verified heads, checkpoint identity and any unacknowledged tail.
It preserves bytes and recorded leases, including at full capacity. It does not
verify referenced policy/scientific content or adopt a later tail. The startup
anchors protect the prefix they identify; retain newer acknowledged anchors
separately when stronger rollback detection is needed. Hashes are integrity
anchors, not signatures. Windows directory/power-loss qualification remains open.

### Review warning opportunity for one event and site

Append `--warning-review CASE.json --warning-review-sha256 CASE_SHA256` to
`decision inspect` to compare a threshold crossing, the earliest availability
under a declared oracle and, when available, the first qualifying client
presentation or continuous observation without a presentation. The case is an
independently prepared, hash-pinned input. The command checks its decision scope
and reports the submitted inputs alongside the derived intervals.

Use `eew.warning-opportunity-case/1` for presentation timing. Version
`eew.warning-opportunity-case/2` accepts `client_no_action_observation` in
place of `first_action`. Set `first_action` to null in that case. All digests
are lowercase hex SHA-256. The file has a 64 KiB limit.

| Fields | Meaning |
| --- | --- |
| `schema_version`, `decision_registration_sha256`, `acknowledged_sequence`, `acknowledged_commit_sha256` | Format and exact inspected acknowledged scope |
| `event_reference_sha256`, `event_window_utc_nanos` | Original event reference, or null when unavailable, and two ordered, inclusive UTC epoch nanosecond bounds |
| `target_identity_sha256`, `target_snapshot_sha256`, `threshold_definition_sha256` | Exact site and site revision, with the threshold definition and its units. Use the original policy profile digest when comparing a recorded action. |
| `evidence_class` | Evidence class of the timing case |
| `threshold_crossing` | Timing object, or null when unavailable |
| `oracle` | A `rule_id`, `registration_sha256` and `availability` timing object, or null when unavailable |
| `first_action` | A `decision_commit_sequence`, its exact `decision_commit_sha256`, the `decision_evaluation_sha256` and a `presentation` timing object, or null when unavailable |
| `client_no_action_observation` | Version /2 only. A single client observation for the named site, threshold and event window, described below. |

Each timing object carries `basis`, `source_sha256`, `clock_identity_sha256`,
integer `original_nanos` and optional `utc_alignment`. The alignment carries
`reference_sha256`, signed `utc_minus_original_nanos` and unsigned
`total_uncertainty_nanos`. Supply an uncertainty bound that includes the
clock alignment and uncertainty of the timing reference or model. The command
checks that the entire aligned time interval falls inside the declared event
window. It subtracts conservative interval endpoints and preserves the original
stamps and clock identities in the report.

An actual threshold crossing uses `observed_site_threshold`. Oracle availability
uses `recorded_packet_availability` for prospective or captured-latency evidence,
or `capture_fitted_packet_availability` for modeled-latency evidence. Declare the
eligible sensor and telemetry/packetization rule in the pinned registration.
The independently observed first qualifying presentation uses
`observed_client_presentation`. It requires a matching active revision,
evaluation, threshold profile and site snapshot in the specified original
acknowledged commit of the inspected journal. The action remains reviewable after
its expiry. This comparison requires a fully acknowledged revision history.
A decision timestamp supplies no client presentation.
`nominal_s_arrival`, `authored_replay`, `unqualified_utc` and
`process_monotonic` readings can be retained as inputs and yield no qualified
interval for comparison.

For `client_no_action_observation`, submit the `observed_client_no_action`
basis, the monitored `client_identity_sha256`, the trace's `source_sha256`,
one `clock_identity_sha256`, its `original_interval_nanos` as two ordered
endpoints, `utc_alignment` and `continuity` (`continuous` or `incomplete`).
Use `continuous` only when the referenced trace establishes that an independent
observer continuously monitored this client's presentation for the named case
and saw no qualifying action. If the observer has a gap, use `incomplete`.
The same alignment and uncertainty bound apply to both endpoints. The latest
possible observation start must fall at or before the event window start, and
the earliest possible observation end must reach the latest possible threshold
crossing. The inspected history must be fully acknowledged and its evidence
class must match the case as `prospective` or `captured_latency_replay`.

An oracle whose upper lead bound is zero or negative offers no advance warning
under that rule. A strictly positive interval below three seconds remains a
separate outcome. An avoidable processing or delivery delay requires at least
three seconds at the lower oracle bound and less than three seconds at the upper
actual lead bound. An independently observed action that meets the target remains
visible even when it beats the oracle. With a complete no-action observation
and at least three seconds at the lower oracle bound, the review reports no
client action despite the declared opportunity. Actual lead remains unavailable.
Missing measurements, uncertain boundary ordering and incomplete coverage leave
the applicable verdict unresolved. Stage attribution and field qualification
require additional evidence. The caller retains custody of the referenced
oracle, threshold, clock and client observation artifacts. The review records the
case's declared evidence class and leaves prospective metric eligibility disabled.

## Verify referenced artifact bytes

To check the bytes behind recorded references, use the separate read-only command:

```sh
cargo run -p eewctl -- decision verify-content --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --artifact-root LOCAL_ARTIFACT_ROOT --json
```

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

## Verify referenced event revisions

To resolve the event identities named by decisions, supply the independently
anchored stopped event history as well:

```sh
cargo run -p eewctl -- decision verify-events --root PRIVATE_DECISION_ROOT --registration-sha256 RETAINED_DECISION_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_DECISION_SEQUENCE --acknowledged-commit-sha256 RETAINED_DECISION_COMMIT_SHA256 --event-root PRIVATE_EVENT_ROOT --event-registration-sha256 RETAINED_EVENT_REGISTRATION_SHA256 --event-acknowledged-sequence RETAINED_EVENT_SEQUENCE --event-acknowledged-commit-sha256 RETAINED_EVENT_COMMIT_SHA256 --json
```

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

## Continue a decision journal

A stopped registered decision root can explicitly continue into a new bounded
journal, including when the old journal is full:

```sh
cargo run -p eewctl -- decision continue --root PRIVATE_OLD_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --destination PRIVATE_NEW_ROOT --software-sha256 CALLER_SOFTWARE_SHA256 --configuration-sha256 CALLER_CONFIGURATION_SHA256 --json
```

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

## Inspect an event lifecycle journal

A stopped registered lifecycle root, including one at capacity, can be inspected
without clock recovery or new acknowledgement. Supply the registration hash and
an acknowledged head from your independently retained trusted records:

```sh
cargo run -p eewctl -- lifecycle inspect --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --json
```

The command verifies the control chain and every ledger commit, and reports
recorded events, checkpoint hash, acknowledged head and any verified later tail.
Leases remain as recorded; present validity is not evaluated. It does not adopt
or repair a tail, initialize a root, or enable warnings. Inspection holds the
existing writer lock until it finishes, so stop the lifecycle owner first.
Ledger and control directories are resolved when opened; later working-directory
changes do not redirect commits or acknowledgements.

## Continue an event lifecycle journal

To continue a stopped verified journal into a new directory, supply the same
retained anchors and declare the successor genesis producer identities:

```sh
cargo run -p eewctl -- lifecycle continue --root PRIVATE_ROOT --registration-sha256 RETAINED_REGISTRATION_SHA256 --acknowledged-sequence RETAINED_SEQUENCE --acknowledged-commit-sha256 RETAINED_COMMIT_SHA256 --destination PRIVATE_SUCCESSOR_ROOT --software-sha256 DECLARED_SOFTWARE_SHA256 --configuration-sha256 DECLARED_CONFIGURATION_SHA256 --json
```

Continuation retains every old byte, seals the old writer, and copies the exact
replay-verified checkpoint. Event namespace, allocation, revisions, lineage and
recorded clock state carry forward; local commit numbering starts at one.
The output supplies successor registration/head anchors to retain independently.
An exact interrupted handoff can be retried with the same arguments. Inspection
reports sealed or intent-only roots; they cannot resume writing.

Inspect the successor using its anchors and `--predecessor-root PRIVATE_ROOT`.
For subsequent continuations, repeat that option for all retained predecessors
in oldest-to-newest order. Start its offline owner with:

```sh
cargo run -p eewd -- --serve --lifecycle-root PRIVATE_SUCCESSOR_ROOT --lifecycle-predecessor-root PRIVATE_ROOT
```

Each startup verifies every retained predecessor and seal before applying the
usual conservative clock recovery. Missing or corrupt history refuses startup.
Paths are runtime inputs and may point to unchanged retained roots on another
local storage tier. Chains stop at eight journals; quotas are inherited, old
history is not deleted, and further growth is refused. The dedicated continuation
controls add at most 68 KiB per sealed journal. Hostile directory mutation and
Windows power-loss durability remain unqualified; no warning capability is added.
