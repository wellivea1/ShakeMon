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

The ordinary local endpoint serves one console at a time. After opening the
endpoint, the console has five seconds to exchange the initial hello. If the
peer stays silent, the console ends that attempt, shows a disconnect and retries.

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

### Authenticate application configuration

Generate a dedicated local configuration key and retain its public key through a
trusted channel. Sign the exact TOML file used by a daemon startup mode that
reads application configuration. Run the commands from a private directory
outside the source tree.

```sh
eewctl --json development-signing-key --output config-key.pkcs8
eewctl --config application.toml config sign --signing-key config-key.pkcs8 --output application.sig
eewd --dry-run --config application.toml --config-signature application.sig --trusted-config-key PUBLIC_KEY_HEX
```

Use the public key from `public_key_hex` in the key-generation result. The daemon
authenticates one bounded read of the TOML and validates those exact bytes. Any
edit, including a line-ending change, requires a fresh signature. The signature
covers the TOML content and its application scope. Provider access, storage path
validation, and other activation checks retain their existing requirements.

The detached signature contains `eew.eewd.application-toml-signature/1`, an LF,
128 lowercase hex digits of Ed25519 signature, and an LF. The signing message
is the ASCII header without its LF, followed by NUL, `ed25519`, NUL, `sha256`,
NUL, and the 32 raw SHA-256 digest bytes of the original TOML.

### Authenticate local backend messages

The platform-local connection optionally authenticates development sender
messages. Generate a new private key with
`cargo run -p eewctl -- development-signing-key --output PRIVATE_PATH --json`.
Keep that PKCS#8 file private. Start the daemon with
`cargo run -p eewd -- --serve --development-signing-key PRIVATE_PATH`, then start
the console with `cargo run -p eew-console -- --trusted-backend-key PUBLIC_KEY_HEX`,
using the public pin emitted by the key command. The output contains no private
key bytes and existing key files are never overwritten. Up to eight distinct pins
can be supplied by repeating the console flag during explicit manual rotation.
An invalid pin stops connection startup. Open **System status** in the console
to see the configuration error.

Pinned connections reject unsigned/tampered, expired, replayed or out-of-order
messages. Reconnect uses a fresh challenge and the existing state snapshot;
scientific identities, leases and replay clocks retain their meanings. The status
rail shows the verified development sender fingerprint. Without these explicit
options, the existing protected-local /3 connection remains available. See the
[signed local byte contract](../../schemas/local-client/signed-v1/README.md).
Development signatures do not qualify a clock, model or operator, and enable no
network endpoint, external warning delivery or protective action.

The signed regional decision relay publishes an idle heartbeat every two
seconds. After eight seconds without a validated regional state message, the
console marks the link disconnected, retains its last recorded decision cut and
retries. Decision expiry belongs to the recorded owner. An ordinary paused
archive has no periodic publication requirement.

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
