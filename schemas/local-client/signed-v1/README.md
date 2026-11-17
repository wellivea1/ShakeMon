# Development signed local messages /1

This optional carrier transports the unchanged local-client /3 server logical
messages through the existing platform-local endpoint. Default /3 framing remains
available. Both ends must explicitly select signing; pinned clients refuse an
unsigned fallback. This authenticates development sender bytes, with no operator,
scientific, warning-delivery or protective-action authority.

The client sends `SignedSessionRequest` as length-prefixed JSON:

- `schema_version`: `eew.local-client.development-signed-session/1`;
- `session_nonce`: fresh CSPRNG 32-byte challenge as 64 lowercase hex digits;
- `hello`: the existing /3 client hello, including its logical-message size bound.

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
history are validated before reporting evaluation custody. Decision heads retain
their recorded audit clocks. The signed transport lease uses receiver host clocks.

The default exits after the first coherent state update. Set `--maximum-updates`,
`--maximum-sessions`, `--deadline-millis`, and `--maximum-output-bytes` for a
bounded inspection. A disconnect withdraws session availability. Reconnect
uses a fresh challenge and snapshot. A terminal transcript record reports the
number of observed updates and whether the requested count was reached. A
partial transcript from an interrupted process only attests to its retained prefix.
