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
repetition with different payload bytes is refused. Repeated/reordered transport
input is recorded and withheld from scientific processing.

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

The station runtime can invalidate selected stations for one connection without
resetting stations selected elsewhere. A failed station remains local; an observed
processing-authority clock failure is global and latched. No regional association,
warning decision, external delivery or protective action is enabled by this mode.
Continuous retirement, restart, asynchronous persistence, broader reconciliation
and independent signed shadow delivery remain separate implementation work.
