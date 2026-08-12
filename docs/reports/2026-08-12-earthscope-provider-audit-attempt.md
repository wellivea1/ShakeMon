# EarthScope provider-audit attempt

## Identity and verdict

- Date: 2026-08-12
- Iteration: 0
- Protocol: `eew.provider-audit-protocol/1`
- Frozen protocol commit: `a09d042fa708e09956b768f903fd01be49531d70`
- Evidence class: component-only, live provider preflight
- Machine record:
  [`2026-08-12-earthscope-provider-audit-attempt.json`](2026-08-12-earthscope-provider-audit-attempt.json)
- Attempt outcome: **fail**

The single pre-registered EarthScope attempt negotiated SeedLink 4 and received
an `INFO STREAMS` response, but the response did not contain the exact registered
`IU_ANMO / 00_B_H_Z / 2D` source. The probe stopped before sending a data request.
It did not collect a waveform packet, calculate packet-specific data age, retry,
retain raw provider bytes, or create the planned observation file.

This is a negative provider-inventory preflight. It is not evidence that the
station is absent from EarthScope, because the attempt does not distinguish live
inventory absence from a client or query compatibility problem.

## Registered scope and observed execution

The protocol was committed before contact. It fixed one connection, no
heartbeat, no reconnect, one source selector, at most four data packets, bounded
payloads, a 45-second monotonic deadline, and no raw retention.

Exact command:

```text
cargo xtask provider-audit earthscope-preflight --output docs/reports/2026-08-12-earthscope-provider-audit-observation.json
```

Observed process result:

```text
xtask: INFO response omitted registered station
error: process didn't exit successfully (exit code: 1)
```

The process took three seconds as observed by the command runner. Code ordering
proves that `HELLO`, `SLPROTO 4.0`, `USERAGENT`, and the bounded INFO query
completed before this diagnostic, while `STATION`, `SELECT`, `DATA`, and `END`
had not run. No credentials were used.

## Provider and terms evidence

The [EarthScope SeedLink documentation](https://docs.earthscope.org/service/seedlink)
lists `rtserve.earthscope.org`, SeedLink 4 support, a five-connection ceiling,
and a four-minute minimum heartbeat interval. It welcomes respectful access to
available data but gives no availability, completeness, continuity, or latency
guarantee. The audit used one connection and no heartbeat.

EarthScope describes the [Global Seismographic Network](https://www.earthscope.org/gsn/)
as free, real-time, open-access data. The [FDSN IU registration](https://fdsn.org/networks/detail/IU/)
identifies the network and DOI `10.7914/SN/IU`. The
[EarthScope terms](https://www.earthscope.org/terms-of-service/) require service
acknowledgement and respectful automated use, with citation details on its
[citation page](https://www.earthscope.org/how-to-cite/).

These sources support the one respectful access attempt. They do not establish a
repository redistribution right. Local payload retention was deliberately not
exercised, and raw redistribution remains blocked.

## Risk and gate disposition

| Item | Verdict | Evidence effect |
|---|---|---|
| R1 public real-time data sufficiency | insufficient evidence | No data packet or channel census was obtained. |
| R2 provider packetization/latency | not run | No packet-specific sample time or data age exists. |
| R6 storage sustainability | not run | Zero data packets cannot establish byte rate. |
| R7 rights/distribution | partial access terms only | Bounded access posture is documented; retention and redistribution remain unresolved. |
| R15 clock validity | not run | No age calculation was produced, and host/provider clock quality remains unknown. |
| R16 provider change/compatibility | negative preflight | The current endpoint negotiated v4, but the exact registered inventory query did not match. |
| DP-1, DP-5, DP-14 | insufficient evidence | No production provider, packet-processing, or ledger path was exercised. |
| Scientific and public-candidate gates | not run | No scientific candidate or prospective operation exists. |

No risk is retired by one failed preflight. No accuracy, warning-time, latency,
availability, continuity, or resource-use improvement is claimed.

## Implementation and deterministic evidence

[`ADR-0002`](../../adrs/0002-iteration-0-provider-audit-boundary.md) reconciles
the Iteration 0 audit need with ADR-0001's production-ingestion deferral. The
audit probe remains inside `xtask`; it is unreachable from `eewd`, `eew-core`,
and `eew-capture` and is excluded from ordinary CI execution.

Focused tests cover valid SeedLink transport headers, invalid signatures,
oversized payload lengths before allocation, required data-packet station
identity, and the INFO-packet empty-station case. The Python evidence validator
rejects malformed or safety-inconsistent audit records. Final repository gate
outcomes are recorded in `docs/STATUS.md` after execution.

## Limitations and next action

- The public-data connection was plaintext and unauthenticated.
- The INFO payload was bounded and parsed in memory but not preserved or hashed
  after the source mismatch, limiting diagnosis.
- No official installed SeedLink diagnostic client was available for an
  independent compatibility comparison.
- The failure does not prove the registered source is unavailable.
- SEC-001 still blocks any provider bytes from the production capture format.

The next bounded action is to add a deterministic local SeedLink 4 mock-server
integration test for matched and empty INFO responses, then pre-register a
separate inventory-only query before any second provider contact.
