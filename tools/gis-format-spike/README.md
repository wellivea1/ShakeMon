# GIS-3 offline format comparison

This standalone Rust crate executes the registered `EXP-0006` comparison. It
is excluded from the production workspace so its candidate parser and offline
writer dependencies cannot enter the application dependency graph by accident.

From the repository root, reproduce the pre-timing package inventory with:

```powershell
cargo run --release --bin eew-gis-format-spike `
  --manifest-path tools/gis-format-spike/Cargo.toml -- `
  build --output target/gis3-package-build
```

The output directory must not exist. The command admits the checked-in
Natural Earth context through `eew-map-context`, generates the registered
synthetic fixture, independently builds each candidate twice, rejects any
byte drift, reopens the candidates through their bounded runtime paths, and
writes `package-inventory.json` last. Candidate package files remain generated
evidence under `target/`; their exact lengths and hashes are tracked in
[`evidence/package-inventory.json`](evidence/package-inventory.json).

After that deterministic gate, reproduce the GeoPackage-only malformed-input
and resource suite with a new work directory and report path:

```powershell
cargo run --release --bin eew-gis-format-spike `
  --no-default-features --features fault-harness `
  --manifest-path tools/gis-format-spike/Cargo.toml -- `
  faults --input target/gis3-package-build `
  --work target/gis3-geopackage-fault-work `
  --output target/gis3-geopackage-fault-report.json
```

Every mutation is independently rebuilt byte-for-byte, then executed in its
own child process. On Windows the child is created suspended, assigned to a
one-process Job Object carrying a hard 256 MiB committed-memory cap, and only
then resumed. The harness separately samples peak resident working set and
enforces the registered two-second wall limit. The exact local evidence in
[`evidence/geopackage-fault-report.json`](evidence/geopackage-fault-report.json)
contains 89/89 passing cases, including three dangerous WKB count mutations,
all 11 cancellation checkpoints, prohibited SQLite policy operations, lock and
replacement behavior, and the complete deterministic corpus hash.

Only after that safety gate, run the GeoPackage packaging/license and timing
evaluator from a new work directory:

```powershell
cargo run --release --bin eew-gis-format-spike `
  --no-default-features --features timing-harness `
  --manifest-path tools/gis-format-spike/Cargo.toml -- `
  evaluate --input target/gis3-package-build `
  --work target/gis3-geopackage-timing-work `
  --output target/gis3-geopackage-packaging-timing.json
```

The parent first builds separate baseline-only and GeoPackage-only release
probes in clean target directories. It records the exact PE/import table,
feature-resolved release Cargo/license graph, bundled SQLite C-amalgamation
compiler receipt, offline `cargo deny` verdict, build/incremental resource
receipts, and executable delta. Timing starts only if that packaging gate
passes. The frozen run then measures 31 fresh-process open-only and first-
viewport cases per representation/fixture, plus 20 complete 256-query sequences
in forward, reverse, and left-97-rotated order. Every child is a one-process
Job Object with the registered hard cap; complete per-query observations,
semantics, cache behavior, memory, and I/O receipts are retained. The stopped
PMTiles/MVT stack is never opened or timed.

This is component and registered-synthetic evidence only. It does not establish
cartographic need, scientific accuracy, operational readiness, or permission to
adopt either candidate in production. The PMTiles stack remains stopped by the
preceding semantic gate, and application cache/scientific-scene invariants
remain pending until standalone gates permit integration.
