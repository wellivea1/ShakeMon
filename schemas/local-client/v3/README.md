# Local client protocol, version 3

[Contract index](../../../guide/reference/README.md) ·
[Local-service guide](../../../guide/reference/local-service.md)

This is the message format used by ShakeMon's background service and native
console. Version 3 adds a required backend publication boundary to each snapshot
and delta: it records when the prepared state message is admitted to the local
writer, along with the clock's qualification.

It is the bounded SC-RA-07 successor to the frozen version-1 and version-2
contracts. Scientific payloads and the product envelope are unchanged; earlier
messages keep their original meaning.

The canonical prior schemas and vectors remain under [v1](../v1/README.md) and
[v2](../v2/README.md).
The Rust conformance suite executes all three versions. Current backend/console
sessions use version 3; an older peer is refused during negotiation rather than
being sent a field under an identity it already understands differently.

| Artifact | Contents |
| --- | --- |
| [protocol.schema.json](protocol.schema.json) | Messages in JSON Schema 2020-12 |
| [conformance-vectors.json](conformance-vectors.json) | Positive, negative and reducer vectors |

Both files are canonical. `crates/eew-protocol` implements them, and its
conformance tests load the artifacts from this directory.

## Backend publication boundary

Each version-3 snapshot and delta requires
`eew.local-client.backend-publication/1`:

| Field | Meaning |
| --- | --- |
| `boundary` | `local_state_message_writer_admission` |
| `at_utc` | Backend host UTC reading |
| `at_monotonic` | Process-monotonic reading from the backend service timeline |
| `utc_clock` | Qualification of UTC offset, uncertainty and synchronization source |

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

The base protocol is local and unsigned; optional
[development signing](../signed-v1/README.md) is a separate contract. This
boundary is not a signed external publication timestamp. With unmonitored backend and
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
