# Local client protocol, version 2

Version 2 is the bounded GIS-2 successor to the frozen version-1 contract. It
adds private monitored-site create/replace/delete commands, distinct
`monitored_site_state` and `site_impact` product kinds, and an advertised
`maximum_monitored_sites` limit. It changes no version-1 message in place.

The canonical version-1 schema and vectors remain under `../v1/`, and the Rust
conformance suite executes both versions. Current backend/console sessions use
version 2; a version-1-only peer is refused during negotiation instead of being
sent an enum member it cannot decode.

The logical contract between the headless backend and a local client, most
immediately the native console.

```text
protocol.schema.json        the messages, as JSON Schema 2020-12
conformance-vectors.json    positive, negative, and reducer vectors
```

Both files are canonical. `crates/eew-protocol` implements them, and
`crates/eew-protocol/tests/conformance.rs` loads the vectors from this directory
rather than copying them, so an implementation that drifts from the published
contract fails rather than diverges quietly.

## What this is not

This is a **local** contract. It does not select a transport, byte framing,
authentication, compression, or signatures, and it is not the future signed
public-distribution protocol. Those are separate decisions with separate threat
models, and conflating them here would commit the project to answers it has not
worked out yet.

It also carries no scientific meaning of its own. A product's payload has its
own versioned schema, owned by `eew-products`, and every layer described here
treats it as opaque. A store that understood intensity grids would need changing
every time the science did.

## The shape of it

A session remains: hello, one coherent snapshot, then ordered deltas.

```text
client hello        what the client supports
server hello        what the backend selected, and its identity and bounds
snapshot            every current product, coherent at one journal sequence
delta               an ordered batch of changes, continuing from a sequence
command             replay, private-site, viewport, and diagnostic requests
command result      what happened to one command
protocol error      a failure about the stream rather than one command
```

A delta is accepted only when the service instance matches, the stream epoch
matches, and its `previous_sequence` equals what the client last applied. Any
other case is reported with a recovery — catch up, resnapshot, or reconnect —
and never inferred. The client does not guess missing state; that is the single
rule most of this contract exists to hold.

Four operations act on a product: `upsert`, `finalize`, `cancel`, and `expire`.
There is deliberately no delete. A product that vanishes without a reason is
indistinguishable from one that never existed, and the difference between "the
alert was withdrawn" and "the feed died" is exactly what an operator needs.

## Version-2 GIS additions

Monitored sites are private backend configuration, never stations or scientific
observations. Their current state is projected through the existing coherent
product stream, while mutation remains a bounded command. `create_monitored_site`
allocates identity in the backend; `replace_monitored_site` and
`delete_monitored_site` require the expected site revision. `select_site`
verifies an existing identity but remains presentation state.

The first `site_impact` payload is explicitly unavailable and value-free. An
available successor requires authoritative scientific inputs and its own
versioned product contract; a renderer may not sample map pixels to create it.

Exact coordinates remain on the local transport and are omitted from default
diagnostics. Deletion rotates the backend stream after removing persistent
configuration, so the coordinate is absent from the new snapshot and retained
live journal.

No OS location, geocoder, network request, cloud account, or new CRS is part of
this version.

## Version-1 design corrections retained

The draft bundle
(`EEW_LOCAL_CLIENT_PROTOCOL_BUNDLE.zip`, SHA-256
`d13f80895da78600711da1d297fbca54481d5fc79610fa58028629009cf28fb4`)
was reviewed rather than copied. Four changes were made, each recorded here so
that anyone comparing the two can see what moved and why.

### 1. A `historical_session` product kind

The campaign's historical playback milestone needs the console to see which
session is open, what it was verified against, and why it was refused if it was.
That is backend state with an identity and a lifecycle, which makes it a
product; without a kind for it, it would have had to travel as something else.

### 2. A `superseded` command result status

The console is required to show pending, accepted, rejected, failed, and
superseded commands. Seek and resize produce storms of commands, and the backend
is the only party that knows a request was overtaken before it ran. Without this
status the client would have to infer supersession from silence, which is
indistinguishable from a backend that has stopped answering.

### 3. Client and server hellos are separate types

The schema already modelled them as a `oneOf` discriminated by `direction`, and
they carry genuinely different things: the client offers a set it supports, the
server answers with one selection plus its identity and bounds. The Rust types
match that rather than collapsing both into one struct with optional fields that
are meaningless coming from one side.

### 4. A forward sequence gap asks for catch-up, not a resnapshot

The draft's reducer vector advertised a journal reaching back to sequence 80,
put the client at 102, and then required a full resnapshot when a delta claimed
`previous_sequence` 103. That is inconsistent with its own data: one entry is
missing, the journal says it holds everything from 80, and catching up costs one
bounded reply where a resnapshot discards a coherent projection and re-sends
every product.

The rule implemented instead: a client behind its backend asks to be caught up
when the missing entries are at or above the retention floor the last snapshot
advertised, and asks for a snapshot when they are below it or when it is somehow
*ahead* of the backend. The floor is a lower bound — the journal only moves
forward — so catch-up is attempted only when it might work, and the backend
answers a hopeless request with a resnapshot instruction rather than the client
guessing.

## Running the vectors

```text
cargo test -p eew-protocol
```

The fixtures assert only which side of the accept/refuse line an instance falls
on, not which layer refused it. Whether a rule is enforced by a type or by a
check is an implementation detail, and moving one should not break the contract.
