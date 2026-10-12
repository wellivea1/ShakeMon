# Private development replay reconstruction /1

Schema: `eew.backend.development-replay-reconstruction/1`. The consumer is
`eewd --serve --site-registry PATH --development-replay-checkpoint PATH`.
[The Rust reader](../../../crates/eew-backend/src/reconstruction.rs) defines the
strict JSON representation. Maximum file size is 17 MiB; unknown fields,
unsupported versions, qualification changes and software-hash mismatches refuse.

The header contains `schema_version`, `software_sha256` (existing ContentHash
byte-array representation), `replay` and the exact `qualification` literal in
the reader. `replay: null` records an intentional non-historical state. Otherwise:

- `descriptor_path` is the original absolute descriptor path, preserving its
  spelling for relative input resolution; `descriptor_sha256` hashes its original
  bytes using the existing lowercase Sha256Hex representation.
- `policy_epoch` retains the historical policy namespace separately from the new
  connection epoch. `sites` contains current persistent private configuration.
- `snapshot` uses the existing local /3 draft reader, paused replay clock and
  sequence origin. It contains retained scientific/site/replay envelopes, without
  backend publication observations, host-clock ledger views, health or viewports.
  It is a state bootstrap, not an invented transport or immutable decision journal.
- Optional `policy_context` retains the last usable replay policy preview,
  original private sites, scientific parent envelopes and point references needed
  to reconstruct its existing core checkpoint, allocator and hysteresis. A later
  budget refusal does not replace this usable owner with an empty one.

When present, the snapshot also retains the bounded [original policy evaluation
companion](../../site-policy-evaluations/v1/README.md). Recovery checks its preview,
decision hashes, original scores, references and clocks before adoption. Older
snapshots without this companion remain readable; missing earlier bodies are
explicit and cannot be reconstructed from later observations.

Recovery first re-verifies all original input hashes with the existing bounded
historical reader, using the exact daemon binary identity. It recomputes the
original scientific prefix, rechecks nominal point and submitted-maximum values
and reference bindings at their recorded modeled boundaries, and checks the
policy's existing core records and evaluation bindings before atomic adoption.
Original envelopes/revisions are retained. Missing original maximum references
refuse recovery. Value-free budget/staleness refusals remain value-free: their
bounds, identity and reference bindings are checked, but the original dynamic byte
budget or later admission cursor is not independently reconstructed.

Replay resumes paused; host downtime neither advances the modeled clock nor
renews a lease. Reconnect receives a fresh ordinary /3 snapshot, optionally signed
through the existing development transport. The file covers the last stored
publication/command cut; advances between those cuts may be lost on process failure.
No migration across software hashes
is implemented. Keep the older file and matching binary, or start a separate new
path; never rewrite immutable evidence to force compatibility.

An empty sibling `.NAME.replay-lock` carries the OS-exclusive writer lease. The
bounded blocking worker writes a temporary file, flushes it, then replaces the
owned checkpoint atomically (no-clobber for first creation). The current file's
bytes are checked before replacement. This assumes cooperating writers and a
private directory; it is not an atomic compare-and-swap against arbitrary external
filesystem edits. A five-second wait failure latches publication until restart.
A late worker retains the lease until it finishes, preventing a competing writer.
Directory flush, power-loss and supported-platform qualification remain open.

Session-only sites and host-clock authority ledgers are refused in this development
mode. Completed privacy deletion removes the site from current checkpoint state
and policy context. Registry and checkpoint writes are separate; a partial storage
failure may require operator resolution and refuses acknowledgement/recovery.
The file is private mutable state, not an authenticated audit trail or a claim of
complete historical policy-command replay. Preserve existing immutable ledgers,
their readers and their independent clocks. External delivery and protective
action remain disabled.
