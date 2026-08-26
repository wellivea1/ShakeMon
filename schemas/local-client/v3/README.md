# Local client protocol, version 3

Version 3 is the bounded SC-RA-07 successor to the frozen version-1 and
version-2 contracts. It adds one required backend publication boundary to each
snapshot and delta. It changes no scientific payload or product-envelope
schema, and it does not reinterpret any earlier message.

The canonical prior schemas and vectors remain under `../v1/` and `../v2/`.
The Rust conformance suite executes all three versions. Current backend/console
sessions use version 3; an older peer is refused during negotiation rather than
being sent a field under an identity it already understands differently.

```text
protocol.schema.json        the messages, as JSON Schema 2020-12
conformance-vectors.json    positive, negative, and reducer vectors
```

Both files are canonical. `crates/eew-protocol` implements them, and its
conformance tests load the artifacts from this directory.

## Backend publication boundary

Each version-3 snapshot and delta requires
`eew.local-client.backend-publication/1`:

```text
boundary       local_state_message_writer_admission
at_utc         backend host UTC reading
at_monotonic   process-monotonic reading from the backend service timeline
utc_clock      qualification of UTC offset, uncertainty, and sync source
```

The current daemon emits `host_unqualified`, with no estimated offset,
uncertainty, or synchronization source. A `disciplined` clock is schema-valid
only when all three are present. Deterministic replay time is not a legal
publication clock.

Writer admission occurs after the exact snapshot/delta draft otherwise
preflights and before it enters bounded framing. A later write can still fail
or time out. The timestamp therefore proves neither completed frame output nor
client receipt, validation, rendering, or audio.

Process-monotonic values are comparable only among messages from the same
backend service instance. They are never comparable with product/replay
monotonic values or a client's local timer.

## What this does not measure

This remains a local, unsigned protocol. The boundary is not the signed
external `t_pub` defined by the evaluation plan. With unmonitored backend and
client clocks, the console retains both UTC observations but reports one-way
delivery as explicitly unavailable. It must not subtract the values or display
a latency number.

External distribution, monitored cross-process delivery, visual presentation,
audio, warnings, and protective action require later contracts and evidence.

## Compatibility

- Version 1 retains its original message and product shapes.
- Version 2 retains private monitored-site commands/products and has no backend
  publication field.
- Version 3 retains the version-2 product envelope and site surface, advances
  each message schema identity, and requires publication only on snapshots and
  deltas.
- A version-1 or version-2 state message carrying publication is invalid.
- A version-3 state message without publication is invalid.

## Running the vectors

```text
cargo test -p eew-protocol
```

Positive fixtures must pass both JSON Schema and Rust validation. Negative
fixtures may fail at deserialization or semantic validation; the layer is an
implementation detail, while the accept/refuse boundary is the contract.
