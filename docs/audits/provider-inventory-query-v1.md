# Provider inventory-only query protocol version 1

Protocol identifier: `eew.provider-inventory-query-protocol/1`

Machine registration:
[`2026-08-12-earthscope-provider-inventory-registration.json`](2026-08-12-earthscope-provider-inventory-registration.json)

## Purpose and prior evidence

The first registered EarthScope preflight negotiated SeedLink 4 but received no
exact `IU_ANMO / 00_B_H_Z / 2D` match. That result could reflect current live
inventory or a query/client compatibility problem. This separate Iteration 0
query asks only for the broader stream inventory of `IU_ANMO`. It cannot enter
the SeedLink data phase and cannot request a waveform packet.

This is component-only audit evidence. It cannot establish provider continuity,
packetization, data latency, station completeness, scientific sufficiency, or
operational qualification. An empty response is retained as a valid negative
inventory observation rather than converted into apparent success or retried
with a broader station pattern.

## Frozen wire sequence

After this protocol and its machine registration are committed, one opt-in run
may send exactly:

```text
HELLO
SLPROTO 4.0
USERAGENT eew-iteration0-audit/0.1
INFO STREAMS IU_ANMO *
```

The command is pre-registered as:

```text
cargo xtask provider-audit earthscope-inventory --output docs/reports/2026-08-12-earthscope-provider-inventory-observation.json
```

The [SeedLink 4 protocol](https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html)
permits `INFO` during handshaking and requires one bounded JSON `JI` success or
`JE` error packet. This query sends no `STATION`, `SELECT`, `DATA`, `FETCH`,
`TIME`, `END`, or `ENDFETCH` command. The connection closes after that INFO
packet is validated.

## Bounds and clocks

| Field | Registered value |
|---|---|
| Provider | EarthScope SeedLink Export Service |
| Endpoint | DNS name `rtserve.earthscope.org`, TCP port 18000 |
| Protocol | SeedLink 4.0 |
| Station pattern | exact `IU_ANMO` |
| Stream pattern | `*` |
| Format/subformat pattern | omitted |
| Successful connections | at most one |
| INFO requests | exactly one after negotiation |
| Maximum INFO payload | 262,144 bytes |
| Read/write timeout | ten seconds per operation |
| Observation deadline | 45 monotonic seconds |
| Heartbeat | none |
| Retry or selector expansion | none |
| Credentials | none |

Host UTC records the external receipt boundary. A process-monotonic clock records
local ordering and duration. Neither clock is used to claim packet latency. The
inventory stream start/end timestamps are provider-reported ring-buffer metadata,
not evidence of the arrival time of a requested data packet.

## Validation and retention

The INFO transport header is length-bounded before allocation. The JSON response
must contain non-empty server software and organization fields, at most the exact
registered station, unique stream identities, one-character SeedLink format and
subformat codes, and RFC 3339 start/end times with nonnegative intervals.
Unexpected stations, duplicate stream identities, malformed timestamps, INFO
errors, oversized payloads, invalid framing, timeouts, or storage failures fail
without an observation.

A valid empty station array produces `no_station_match`; an exact station without
streams produces `station_match_no_streams`; an exact station with streams
produces `station_match_with_streams`. The structured station/stream inventory,
INFO payload length, and SHA-256 may be written once. The original INFO JSON bytes
are discarded, no waveform is requested, and no raw provider payload is retained
or committed.

## Terms, stop rules, and claim boundary

The access and attribution sources remain those frozen in
[`provider-data-audit-v1.md`](provider-data-audit-v1.md). The run must stop before
contact if those terms or the documented endpoint posture have materially
changed. It must stop during execution on authentication, a command outside the
frozen sequence, an inability to honor the bounds, or any need to persist raw
provider bytes. There is no automatic retry.

The registration itself makes no provider contact. Ordinary tests and CI use a
loopback mock only. A later live execution must cite the commit that first
contains this unchanged protocol and registration, then preserve a separate
human and machine result even when the inventory is empty.
