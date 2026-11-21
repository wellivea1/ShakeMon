# Local service and recovery

[Guides](../README.md) · [Contract reference](README.md)

This reference covers the connection between the background service and console,
development sender authentication, and private replay recovery. For the ordinary
demo launch, start with [your first run](../getting-started.md).

| Need | Option |
| --- | --- |
| Use the default local connection | `eewd --serve` and `eew-console` |
| Pin a development sender key | `--development-signing-key` on the service; `--trusted-backend-key` on the console |
| Keep a private site registry | `--site-registry PRIVATE_SITES_PATH` |
| Resume a verified private replay checkpoint | Add `--development-replay-checkpoint PRIVATE_CHECKPOINT_PATH` |
| Retain event/decision bookkeeping | See [retained ledgers](ledgers.md); these are separate authorities |

## Local endpoints

On Unix, both applications default to `eew-UID/client.sock` under
`XDG_RUNTIME_DIR` (or the temporary directory). Its parent must be a non-symlink
directory owned by the current user with mode `0700`; the daemon creates missing
directories. Custom Unix endpoints have the same parent requirement. Existing
paths are refused. After an ungraceful stop, verify that no daemon uses the path
before explicitly removing a stale socket. Normal shutdown removes only the
socket created by that daemon instance. Windows keeps its local named-pipe
default; endpoint accept failures stop the daemon with an error.

During reconnect, the console keeps the last coherent cut for inspection. A
snapshot for the same service and stream epoch must retain that sequence and
product state or advance the sequence. A lower sequence or conflicting product
state leaves the last cut in place and the connection unavailable. A new service
or stream epoch has its own sequence.

The daemon drains admitted durable site writes before closing its execution owner.
A site-write acknowledgement timeout leaves storage marked uncertain until restart
and read-back; it does not cancel a filesystem operation. Uninterruptible filesystem
I/O can delay orderly shutdown while the admitted write drains.

## Optional development signing

The platform-local connection optionally authenticates development sender
messages. Generate a new private key with
`cargo run -p eewctl -- development-signing-key --output PRIVATE_PATH --json`.
Keep that PKCS#8 file private. Start the daemon with
`cargo run -p eewd -- --serve --development-signing-key PRIVATE_PATH`, then start
the console with `cargo run -p eew-console -- --trusted-backend-key PUBLIC_KEY_HEX`,
using the public pin emitted by the key command. The output contains no private
key bytes and existing key files are never overwritten. Up to eight distinct pins
can be supplied by repeating the console flag during explicit manual rotation.

Pinned connections reject unsigned/tampered, expired, replayed or out-of-order
messages. Reconnect uses a fresh challenge and the existing state snapshot;
scientific identities, leases and replay clocks retain their meanings. The status
rail shows the verified development sender fingerprint. Without these explicit
options, the existing protected-local /3 connection remains available. See the
[signed local byte contract](../../schemas/local-client/signed-v1/README.md).
Development signatures do not qualify a clock, model or operator, and enable no
network endpoint, external warning delivery or protective action.

## Private replay checkpoints

> [!CAUTION]
> Checkpoints contain private site configuration. Keep their files, directories
> and backups private. Use absolute replay descriptor paths.

For explicit private development replay recovery, add
`--site-registry PRIVATE_SITES_PATH --development-replay-checkpoint PRIVATE_CHECKPOINT_PATH`
to `eewd --serve`. Both parent directories must already exist. Open replay descriptors
by absolute path. The daemon records state before acknowledging state messages or
commands, rechecks the original descriptor and referenced bytes on restart, and
resumes paused with a fresh transport epoch. Original scientific products, replay
policy identities, hysteresis and expiry clocks retain their meanings.

The checkpoint includes private site configuration and must remain private. Only
persistent sites are supported in this mode; host-clock lifecycle/decision ledger
options are separate. A software, input, site or state mismatch refuses recovery
without rewriting the checkpoint. Use the matching binary to read an older
checkpoint, or choose a separate new checkpoint path. Writes have a five-second
deadline; failure pauses state publication and requires restart/read-back. File
flush and atomic replacement are implemented; directory flush, power-loss durability,
qualified delivery and audit authenticity remain open. See the
[development replay checkpoint contract](../../schemas/replay-reconstruction/v1/README.md).

See [playback and seeking](../historical-replay.md#playback-and-seeking) for the
current forward/rewind semantics. A recovered checkpoint is not a claim of
power-loss durability or complete historical policy equivalence.
