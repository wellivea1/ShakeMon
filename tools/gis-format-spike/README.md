# GIS-3 offline format comparison

This standalone Rust crate executes the registered `EXP-0006` comparison. It
is excluded from the production workspace so its candidate parser and offline
writer dependencies cannot enter the application dependency graph by accident.

From the repository root, reproduce the pre-timing package inventory with:

```powershell
cargo run --release --manifest-path tools/gis-format-spike/Cargo.toml -- `
  build --output target/gis3-package-build
```

The output directory must not exist. The command admits the checked-in
Natural Earth context through `eew-map-context`, generates the registered
synthetic fixture, independently builds each candidate twice, rejects any
byte drift, reopens the candidates through their bounded runtime paths, and
writes `package-inventory.json` last. Candidate package files remain generated
evidence under `target/`; their exact lengths and hashes are tracked in
[`evidence/package-inventory.json`](evidence/package-inventory.json).

This is component and registered-synthetic evidence only. It does not establish
cartographic need, scientific accuracy, operational readiness, or permission to
adopt either candidate in production.
