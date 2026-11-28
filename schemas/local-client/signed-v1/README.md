# Development signed local messages /1

This optional carrier transports the unchanged local-client /3 server logical
messages through the existing platform-local endpoint. Default /3 framing remains
available. Both ends must explicitly select signing; pinned clients refuse an
unsigned fallback. This authenticates development sender bytes, with no operator,
scientific, warning-delivery or protective-action authority.

The client sends `SignedSessionRequest` as length-prefixed JSON:

- `schema_version`: `eew.local-client.development-signed-session/1`;
- `session_nonce`: fresh CSPRNG 32-byte challenge as 64 lowercase hex digits;
- `hello`: the existing /3 client hello, including its logical-message size bound;
- optional `recorded_policy_start`: `{ "stream_epoch": "…", "cut": 0 }`, where
  `cut` is a zero-based unsigned 32-bit ordinal. Only the recorded policy relay
  accepts this selector. Omit the field for other signed endpoints.

Every server message is a `SignedMessage` with schema
`eew.local-client.development-signed-message/1`, `signature_algorithm: "ed25519"`,
`key_sha256`, `session_nonce`, `sequence`, `issued_utc`, `expires_utc`,
`message_utf8`, `signature_hex` and `qualification`. Unknown fields refuse.
The public key is an out-of-band raw 32-byte Ed25519 pin. Its SHA-256 is the key
identifier; the message supplies no key to trust. Signature hex is exactly 128
lowercase digits. Sequence is canonical positive uint64 decimal text, starting
at 1, so IEEE-754 JSON number limits cannot alter it. UTC uses the existing
`ProtocolTimestamp` spelling. Lifetime is positive and at most 30 seconds.
Qualification is exactly the literal published in `eew_protocol::signed`.

The Ed25519 signing input is this concatenation, with no implicit JSON
canonicalization or delimiter guessing:

1. ASCII `eew.local-client.development-signed-message/1`, byte zero, ASCII
   `ed25519`, byte zero;
2. decoded 32-byte key SHA-256;
3. decoded 32-byte connection challenge;
4. sequence as unsigned 64-bit big endian;
5. issued Unix nanoseconds as signed 64-bit big endian;
6. expiry Unix nanoseconds as signed 64-bit big endian;
7. UTF-8 logical-message length as unsigned 64-bit big endian;
8. those exact original UTF-8 bytes.

The logical payload retains its negotiated bound. The signed JSON frame is bounded
by twice that bound plus 4,096 bytes for escaping/authentication metadata; its
four-byte big-endian frame prefix is checked before allocation. A decoded carrier
never raises the logical payload bound. Signing covers source metadata, provenance,
numeric spellings and every byte of the original message without reinterpretation.

Receivers check the pinned identity/signature, fresh challenge, contiguous sequence,
supported server message, time window and UTC/monotonic continuity before adoption.
Only an exact latest duplicate is ignored; it renews nothing. Excessive consecutive
duplicates close the connection. Queued messages are checked again for expiry and
clock discontinuity before reducer admission. These are unqualified host-clock
freshness checks, not calibrated latency or public clock qualification.

Reconnect creates a new challenge and starts a new signed sequence. The existing
hello/snapshot/delta reducer reconstructs current state and preserves product
revisions, cancellation/expiry and scientific clock meanings. Old connection
frames cannot satisfy the new challenge. Key rotation/revocation is explicit pin
configuration and reconnect; automated trust promotion remains open.

## Headless experimental decision receiver

`eewctl decision receive-shadow --trusted-key PUBLIC_HEX --output NEW_PRIVATE_JSONL`
opens the platform-local endpoint. Use `--endpoint` for a named local test server.
The receiver runs in its own process. Its transcript retains each fresh session
challenge, original authenticated carrier, receipt and admission clocks, and the
coherent logical cut. Matching original site-policy previews and evaluation
history are validated before reporting evaluation custody. The readable cut includes
current heads, original bounded history and its dropped-record count. Final
cancellations and expiries can remain in history after a head retires. Decision heads retain
their recorded audit clocks. The signed transport lease uses receiver host clocks.

The default exits after the first coherent state update. Set `--maximum-updates`,
`--maximum-sessions`, `--deadline-millis`, and `--maximum-output-bytes` for a
bounded inspection. A disconnect withdraws session availability. Reconnect
uses a fresh challenge and snapshot. A terminal transcript record reports the
number of observed updates and whether the requested count was reached. A
partial transcript from an interrupted process only attests to its retained prefix.

## Relay a finalized recorded policy series

Pass each original segment in order, followed by the finalization file. Each
`--recorded-policy-file` takes a path and the SHA-256 of those exact bytes.

```text
eewd --serve --development-signing-key PRIVATE_KEY --endpoint LOCAL_ENDPOINT
     --recorded-policy-file SEGMENT_0 SEGMENT_0_SHA256
     --recorded-policy-file FINALIZATION FINALIZATION_SHA256
```

Enter the example as a single command. The relay checks the pins, segment and
delivery order, policy declaration, original envelopes, evaluation custody and
final cut count before opening the local endpoint. It accepts up to 64 logical
segments plus finalization, 4096 policy cuts and 64 MiB of encoded products per
snapshot. It reads products from the verified original rows as it serves each
snapshot. Files and lines retain the recorded series limits of 64 and 8 MiB.

For high-volume recorded output, the recorded series index header can include
`"segment_output_parts":{"maximum_files":128,"maximum_file_bytes":67108864}`.
The writer keeps each row whole and rolls over when a part reaches its byte
limit. The selected file count applies across the run, up to 256 parts. The
original total byte limit and free-space reserve also apply. Journal parts use
`segment-NNNNNNNN-part-NNNN.jsonl` and sort in input segment and part order. Pass
each part separately with its pin, followed by `finalization.jsonl`. The
finalization pins the exact ordered part list. The relay requires every
logical segment to close and the supplied pins to match that list.

The first signed session starts at the first policy cut. Subsequent cuts follow
the recorded monotonic intervals. A reconnect receives the source's current
snapshot by default. To receive every cut from a fixed position, pass
`--recorded-policy-cut FIRST_CUT --recorded-policy-epoch ARCHIVE_EPOCH` to
`eewctl decision receive-shadow`. Obtain the archive epoch from a verified signed
hello, or compute `recorded-policy.` followed by the lowercase SHA-256 of
`recorded-regional-policy-relay/1`, a zero byte, and the ordered lowercase file
hashes as ASCII (including finalization, with no separators). Exact sessions
start at the requested cut and retain the original spacing between subsequent
cuts. The receiver checks the signed archive epoch and cut ordinal. On transport
reconnect it asks for the first cut beyond the recorded transcript prefix. For
a new receiver process, use the `cut` and `stream_epoch` from the prior footer's
`recorded_policy_next` with the same trusted key. Requesting a cut outside the
archive ends the session, including when the footer points past the final cut.

Each state snapshot contains the original product heads and authored
audit clock. Its message ID identifies the zero-based cut and cumulative input
count. During a gap a clock-only delta keeps the test transport current without
renewing a decision lease. The host clock supplies the publication and signature
times. The relay closes each session after its final snapshot and remains
available for a new local receiver until stopped.

The opt-in cross-process check in `eewd` consumes authored issue/update/cancel
and expiry cases from the recorded regional producer. Build `eewctl`, set
`EEW_TEST_SHADOW_RECEIVER` to that binary, then run
`cargo test -p eewd --test recorded_regional signed_receiver_observes_original -- --ignored`.
