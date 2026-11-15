# Opt-in native working-state retirement

[Regional provider ingress](development-regional-ingress.md) ·
[Recorded ingress](recorded-regional-ingress.md)

Add `--regional-working-state` to an explicit `--recorded-regional` or
`--development-regional` run to select `retire_superseded_metadata_v1`. It requires
one of those consumers and remains disabled by default. Provider authorization,
finite run limits, original raw capture and scientific thresholds are unchanged.
This is native station processing only; motion, nowcast and source retirement
are separate unfinished consumers.

The selected native producer configuration uses the distinct
`eew-backend/development-station-working-state/1` domain, original scientific
configuration and explicit retirement/reset policy. The old finite constructor's
configuration bytes/hash and behavior remain. A passing check for this policy
does not select a detector, establish phase accuracy or qualify continuous EEW.

## What retires

The existing component group includes its original provider/endpoint, physical
station/location/channel family, metadata provider/endpoint and full metadata
document hash. Those fields and original group readers remain unchanged.

The owner remembers at most 16 current delivery-bound instruments per station,
advancing the selected group only with a later observed sample end. After all
pending windows of an older metadata group have been emitted to the native
processor, the owner removes that superseded group's component/coherence and
detector/refinement state. It reports unfinished refinements discarded at this
boundary. It does not reset the current group or per-source health, response and
resampling history, and does not periodically reset healthy science.

Retirement is not physical or response equivalence. Metadata packaging alone
still creates the existing distinct group and its declared continuity behavior;
this increment removes old working entries without merging their scientific
histories. Cross-provider failover, partial-overlap reconciliation and validated
metadata-equivalence reuse remain open.

## Closed progress and loss

One bounded frontier per delivery-bound instrument records the greatest finalized
window ordinal and its actual selected UTC start. Its key excludes the metadata
document hash but retains waveform/metadata provider and endpoint, network,
station, location and channel family. This lets old document entries retire
without retaining an ever-growing list of document tombstones. The retained full
group is original provenance for the frontier, not a new physical identity.

Input windows at or below that frontier remain late even when recent raw record
IDs have left the bounded duplicate cache, the input has a new transport identity,
or the same sample time arrives with a different metadata document. Existing
per-window handling governs records that also contain later windows. No raw
payload, receipt, metadata epoch, emitted product or frozen result is rewritten.

A scoped loss reset discards pending records and causal state for the affected
station, preserving compact finalized progress and monotonic clock ordering.
Pending windows that never finalized are not declared closed. The reset reports
its discarded backing-record count. Full active horizons still refuse input at
the original bounds; retirement does not raise capacities or hide overload.
Global authority-clock and raw-integrity faults retain their global stop scope.

Response correction keeps immutable model results separate from signal history
in every profile. At most the configured stream count of latest requests is
retained, including explicit unavailable results. Reuse requires the same full
admitted epoch, exact sample rate and sensitivity-frequency bits, and physical
unit. A loss or incomplete-window reset still discards all filter samples and
restarts warmup. A full result cache causes recomputation for another source;
it cannot refuse that source or retain its signal history.

Selected delivery records retain the core's typed `input_observation`, including
accepted, duplicate or late disposition with the original record/time identity.
Working summaries count late/duplicate input withheld and expose the last actual
admission result. An empty native-product list does not conceal a late decision.

## Retained format and cold restart

The input descriptor remains its original v1 format; the explicit command-line
selection is retained in the output. Selected recorded runs emit
`eew.recorded-regional-ingress/2`. Selected provider runs emit
`eew.development-regional/2`, `eew.development-regional.start/2` and
`eew.development-regional.result/2`, with the named working policy. Default runs
retain v1 output identities.

`metadata_group_retired` journal entries retain original group/closed progress and
the number of pending refinements discarded. Selected loss-reset entries include
a closed-progress snapshot. Station `working_state` summaries expose retired
groups, retained frontier count, current component/detector group counts, discarded
refinements/pending records, closed progress and any progress failure. The existing
native scientific configuration and input lineage remain visible.

A provider run can explicitly initialize a cold successor from a pinned,
successfully finalized `eew.development-regional.result/2`, `/3` or `/4`:

```text
eewd --development-regional /data/next-regional.json --regional-working-state \
  --regional-predecessor /data/previous-run/result.json \
  --regional-predecessor-sha256 <exact-result-sha256>
```

Use absolute paths for the platform. The successor requires new run directories,
the same selected provider/endpoint/subscription identities, exact metadata pins
and provenance, and the same native scientific configuration identity. Original
profile and metadata copies and every retained raw capture are checked before
reservation or provider contact. Each frontier must have an original raw record
covering its exact delivery/metadata group and closed window. Duplicate,
out-of-bound, unwitnessed, failed or incomplete progress is refused.

The result pin identifies a trusted producer's finalized snapshot. Coverage
witnesses do not re-execute or independently certify its prior scientific work.
The reader restores only bounded finalized-window frontiers into fresh native
state. New real host clocks start their own monotonic domain; no old monotonic
reading, filter history, pending refinement or provider resume cursor is adopted.
All scientific stages start cold with their ordinary visible warmup. Old input
remains late, including with a new transport identity or metadata document.

Cold successors emit `/4` regional, connection-start and result identities,
retain predecessor provenance, every provider root and one direct original raw
receipt reference per frontier, and journal
`closed_progress_restored`. The original v1/default and v2/fresh-run outputs remain
unchanged. A v2 predecessor additionally needs the original first-profile path
for each secondary provider to locate its retained root. A v3 predecessor uses
its pinned root index and immutable profile copies. Both legacy formats require
a covering raw record in that predecessor's own capture; inherited progress from
an entirely quiet provider can be insufficient evidence in v3.

A v4 successor carries an unchanged frontier's original witness across quiet
runs. Advancing a frontier replaces its witness with a covering current raw
record. This retains at most the existing 32 frontiers per station, independent
of the number of restarts, without traversing a growing chain of results. Every
receipt field, manifest, chunk, full delivery/metadata group and exact window
coverage is verified before recovery. Missing, duplicate, altered or unavailable
witnesses refuse recovery before creating run directories or contacting a
provider. Results have an 8 MiB reader/writer bound. Original capture-root and
witness locations must remain available; relocating them is unsupported.

This is finalized-predecessor recovery. Interrupted tails, exact replay of prior
live clock reads, automatic provider resume and continuous operation remain
unsupported. Interrupted evidence stays incomplete. There is no warning or
protective-action delivery authority in this mode.

Authored checks exercise the original 32-group failure, 40 metadata documents,
bounded active state, independent-station native equality, duplicate-cache
eviction, fresh-identity old input, pending-window deferral, loss/reset replay and
actual active-horizon overload. Separate daemon processes exercise a quiet middle
provider, retained original witnesses, old-input refusal and legacy v3 reads.
Natural unchanged-metadata numerical preservation
has a separate opt-in retained-input check. Its result must be read independently;
an ignored test supplies no passing evidence.
