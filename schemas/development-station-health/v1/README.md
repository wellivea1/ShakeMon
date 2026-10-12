# Development station input health /1

`StationState` carries `eew.product.development-station-health/1` from the concrete
finite development station owner. The [typed reader](../../../crates/eew-backend/src/live_station/view.rs)
is shared with the reference client. This product carries input/processing health;
it creates no ground-motion amplitude, uncertainty, source or alert.

The bounded view retains up to 64 configured canonical channels and the latest
admitted record per channel: original provider/endpoint/session, capture record
and payload hash, metadata snapshot/epoch hashes, station coordinates, sample UTC,
receipt UTC/monotonic time and original evidence class. Processing configuration
identity, consumed/supported frames, candidates/picks, continuity resets, known
loss events, discarded batches, failure and finite-run completion remain explicit.

Connection state comes from transport events. Recent admitted-channel census uses
the declared monotonic receipt-silence limit, separately from transport connection
and metadata retrieval freshness. Backend publication uses the same process clock
as capture and processing. Host UTC and source-clock accuracy remain unqualified;
`data_age_qualified` and `warning_capability` must be false. Latency is unavailable.
Input mode distinguishes development provider execution from injected fixtures.

The process-local watch view retains the entire bounded prefix of original native
candidate/pick envelopes, so coalescing cannot lose them. Backend attachment
replaces demo state at a fresh transport epoch; later malformed/conflicting or
oversized cuts are refused before adoption. Native scientific envelopes retain
their original IDs, revisions, payloads, timing and configuration identities.
Existing local framing, ordering, signing, freshness and reconnect apply.

This engineering path does not establish timely natural three-component coverage,
detector selection, calibrated uncertainty, measured live latency, RT0 activation
or public warning qualification. Capture and diagnostic file readers are unchanged.
