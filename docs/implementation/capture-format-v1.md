# Capture envelope and manifest format 1

Status: implemented groundwork format. Evidence class: synthetic/fault-injection
and component-only.

Format 1 preserves one exact opaque transport payload. It is not miniSEED, does
not parse waveform samples, and is intentionally not optimized for live capture.

## Record identity and duplicate policy

The exact identity tuple is:

```text
provider
endpoint
transport session
original source identifier
record sequence
```

The canonical source identifier is retained separately and never replaces the
original. The record ID is SHA-256 over deterministic JSON serialization of the
validated tuple.

- Same identity and same payload: `duplicate` error.
- Same identity and different payload: `identity conflict` error.
- Neither case overwrites or silently succeeds.

## Binary envelope

All integer prefix fields use network byte order.

| Offset | Width | Field |
|---:|---:|---|
| 0 | 8 | ASCII magic `EEWCAP01` |
| 8 | 2 | envelope format version (`1`) |
| 10 | 4 | JSON header byte length |
| 14 | 8 | payload byte length |
| 22 | variable | UTF-8 JSON header |
| following | variable | exact original payload bytes |

The header is a deny-unknown-field structure containing schema version, record ID,
all identity fields, sequence, server UTC arrival nanoseconds, process-monotonic
arrival nanoseconds, evidence class, payload length, and payload SHA-256. The
header is limited to 64 KiB and payloads to 16 MiB. The configured default maximum
is smaller. Declared lengths must equal the complete file length; trailing data is
rejected.

The chunk ID is SHA-256 over the complete envelope. Chunk files are named
`<chunk-id>.eewc`.

## Manifest

The canonical compact JSON manifest is named `<record-id>.manifest.json` and
contains:

- `manifest_format_version` (`1`);
- `capture_format_version` (`1`);
- record ID;
- chunk ID and content-addressed file name;
- chunk byte size;
- payload SHA-256 and byte size.

Verification calculates and reports the manifest SHA-256. A manifest is committed
only after its chunk is finalized. Readers validate both versions before using
later fields.

## Finalization and platform guarantees

The filesystem implementation creates a temporary file in the destination
directory, writes all bytes, flushes and synchronizes the file, then uses
`tempfile::persist_noclobber` so an existing final object is not replaced. The
final file is synchronized again. Unix builds also synchronize the containing
directory through the portable standard-library file handle.

Windows final files are flushed, but Rust's portable standard library does not
open a directory with Windows backup semantics, so directory-entry durability
across sudden power loss depends on NTFS/storage behavior. FAT, removable, network,
virtualized, and unusual filesystems may provide weaker no-replace or crash
durability guarantees. Local success must not be generalized to every storage
stack. A live-capture deployment requires filesystem-specific fault testing.

After interruption, `.eew-capture-*.tmp` files are explicit incomplete writes.
Finalized chunks without a manifest are explicit orphans. Missing chunks, corrupt
JSON, unsupported versions, malformed lengths, file-name traversal, field
disagreement, and payload/chunk hash mismatches all fail verification.

## Compatibility

Format-1 readers must remain available after a later writer ships. Immutable
objects are never migrated in place. A successor needs a compatibility statement,
old-reader/new-writer and new-reader/old-writer tests where supported, and an ADR
when semantics change.
