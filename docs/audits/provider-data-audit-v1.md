# Provider data-audit protocol version 1

Protocol identifier: `eew.provider-audit-protocol/1`

## Purpose and claim boundary

This Iteration 0 protocol gathers a minimal, reproducible observation of a
candidate real-time provider before any production ingestion is designed. It
addresses risks R1, R2, R6, R7, R15, and R16 only by recording what can and
cannot be observed. It does not implement an earthquake detector, create an EEW
latency benchmark, qualify a provider, or authorize Iteration 0.5.

The observation is `component_only` evidence in `live_provider_preflight` mode.
It is not captured-latency replay because no frozen candidate consumes the
bytes. A single short observation cannot establish availability, continuity,
latency distribution, or scientific sufficiency.

## Registered EarthScope preflight

The first execution is fixed before observing its outcome:

| Field | Registered value |
|---|---|
| Provider | EarthScope SeedLink Export Service |
| Endpoint | DNS name `rtserve.earthscope.org`, TCP port 18000 |
| Protocol | SeedLink 4.0 |
| Connection count | one |
| Heartbeat | none |
| Station | `IU_ANMO` |
| Stream selector | `00_B_H_Z.2D` |
| Maximum data packets | four |
| Maximum data payload | 65,536 bytes per packet |
| Maximum INFO payload | 262,144 bytes |
| Read/write timeout | ten seconds per operation |
| Observation deadline | 45 monotonic seconds after connection begins |
| Reconnect | none |
| Raw retention | none; compute in-memory SHA-256 and discard |

The registered stream maps to FDSN source identifier
`FDSN:IU_ANMO_00_B_H_Z`. The current FDSN station metadata describes it as a
40-sample-per-second broadband, high-gain, vertical seismometer channel with
reported scale units of `m/s`. Those metadata are inventory context only; this
audit neither converts units nor decodes waveform samples.

The plaintext endpoint is accepted only for this non-authoritative public-data
preflight because the current workspace intentionally has no network/TLS
production boundary. It provides no transport confidentiality or server
authentication. A future provider adapter must use a reviewed authenticated
transport and close SEC-001 before it can enter the production capture path.

## Terms and attribution disposition

Sources reviewed on 2026-08-12:

- [EarthScope SeedLink service documentation](https://docs.earthscope.org/service/seedlink)
- [EarthScope Terms of Service](https://www.earthscope.org/terms-of-service/)
- [EarthScope GSN description](https://www.earthscope.org/gsn/)
- [FDSN IU network registration](https://fdsn.org/networks/detail/IU/)
- [EarthScope citation guidance](https://www.earthscope.org/how-to-cite/)
- [FDSN SeedLink 4 protocol](https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html)
- [FDSN source-identifier definitions](https://docs.fdsn.org/projects/source-identifiers/en/latest/definition.html)

Registered disposition:

- access: `permitted_with_conditions` for this single respectful connection;
- local payload retention: `not_exercised`;
- repository redistribution: `not_authorized_for_repository`;
- attribution: retain provider, IU network DOI `10.7914/SN/IU`, and EarthScope
  service acknowledgements in any later publication that uses the data.

EarthScope welcomes access to available SeedLink data while limiting connection
and heartbeat behavior and disclaims continuity, completeness, availability, and
latency guarantees. EarthScope describes GSN as free, real-time, open-access
data. These statements support the bounded access decision; they do not prove a
right to redistribute raw records from this repository or remove
network-specific citation duties.

## Observation procedure

The opt-in command is:

```text
cargo xtask provider-audit earthscope-preflight --output <new-json-path>
```

It must never run in ordinary tests or CI. The command:

1. resolves the documented DNS name and opens one bounded connection;
2. negotiates SeedLink 4.0 and sends an identifying user agent;
3. requests bounded `INFO STREAMS` metadata for the registered source;
4. records the stream's ring-buffer end time and the host UTC receipt time;
5. selects exactly one stream and requests only new real-time packets;
6. records each packet arrival using UTC and monotonic clocks;
7. validates the bounded SeedLink header and station identity;
8. hashes then discards every opaque payload without miniSEED decoding;
9. writes one new JSON observation and refuses replacement.

UTC is used for provider timestamp comparison. Monotonic time is used for local
ordering, intervals, and duration. They are never subtracted across clock
domains.

## Registered metrics and interpretations

The versioned JSON must record:

- exact provider DNS name, observed IP, port, protocol, server greeting, and
  selection;
- terms verdicts and source URLs;
- stream inventory identity, format, ring-buffer interval, INFO payload size,
  and hash;
- INFO end-time age at local receipt in milliseconds;
- packet arrival UTC, monotonic offset, interarrival interval, provider station
  identity, sequence, format, size, and payload hash;
- whether observed station sequence numbers are strictly increasing and
  consecutive;
- raw-retention and qualification flags.

The INFO end-time age is `observed_unqualified`: the host UTC offset and provider
timestamp accuracy are not independently measured, and the value is not tied to
the exact opaque data packets. It is not transport latency or EEW latency.
SeedLink 4 explicitly says that a sequence-number gap does not imply missing
packets, so sequence observations alone cannot establish continuity.

## Failure and stop rules

The command fails explicitly and emits no apparent-success record for DNS,
connection, timeout, command rejection, unexpected station/stream/format,
invalid signature or code, oversized length, malformed UTF-8/JSON/time, empty
sample, clock conversion, serialization, no-replace, or storage failure.

Abort immediately if authentication is requested, the registered source is not
available, the service terms differ from the reviewed posture, the limits cannot
be honored, or raw bytes would be persisted. Do not retry automatically or widen
the selector after viewing an outcome.

## Promotion rule

This protocol can inform the next audit, retention budget, provider inventory,
and threat model. It cannot retire R1, R2, R6, R7, R15, or R16. Production
capture remains blocked on provider-specific retention/redistribution review,
trusted transport, clock-quality measurement, SEC-001 fuzz evidence, and an
accepted Iteration 0.5 decision.
