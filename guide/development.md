# Contributing to ShakeMon

[Guides](README.md) · [Architecture](architecture.md)

Start with a small change that makes the app easier to use, more reliable or
more scientifically defensible. Keep the result easy to review and be clear
about what your checks establish.

## Get oriented

Prioritize a station or processing defect when it prevents a supported alert or intensity estimate. Verify its effect at the sensor and on the user’s map. The parity assessment lists the required comparisons, failure cases and delivery limits. [Map and alert milestone](operator-parity.md)

- [Run the demo](getting-started.md) and [take the tour](console.md).
- Find the responsible package in the [workspace map](architecture.md#find-the-code).
- For a data-format change, read the relevant [contract](reference/README.md)
  and its compatibility rules first.
- Keep binary names, schema identities and serialized fields stable unless the
  change explicitly requires a compatible migration. ShakeMon is still the
  preliminary app name.

## Check the change at the right level

During development, run the focused tests and relevant Clippy checks for the
packages and consumers you touch. For example:

```sh
cargo test -p eew-ingest
cargo clippy -p eew-ingest --all-targets -- -D warnings
cargo fmt --all -- --check
```

Before a code candidate is ready to merge, run the integrated checks:

```sh
cargo xtask ci
```

This includes Rust checks, reference/conformance tests, locked Python quality
checks, deterministic parser cases and dependency policies. The
[reference workspace](../research/eew-reference/README.md) describes its tooling;
the [CI workflow](../.github/workflows/ci.yml) records the tool versions used by
automation. A hosted job that did not execute is not passing evidence.

| Kind of change | Useful evidence |
| --- | --- |
| Documentation | Valid links and examples, consistent terminology, a reviewed diff |
| Routine UI or plumbing | Focused checks; native visual review for layout changes |
| Decoding, units, timing or streaming state | Relevant reference and failure checks, plus representative natural-record checks for the affected path |
| Detector/model choice or a performance claim | Reproducible comparison, appropriate exposure/slices, uncertainty and the relevant frozen criteria |

Documentation-only work does not need a fresh scientific benchmark or a full
rebuild. At an integrated code milestone, use the full checks rather than
treating a small focused test set as the whole release gate.

## Make the result reviewable

Describe the problem, the resulting behavior, the checks you ran and any
remaining limits. Add a regression for a consequential defect. Preserve
pre-existing work and keep unrelated changes out of the commit.

For UI changes, preserve original units, identities, missing/withheld states,
clock qualifications, separate scientific tracks and keyboard access. Private
site coordinates stay behind the explicit Details disclosure. See
[native UI captures](reference/ui-capture.md) for repeatable screenshot options.

For scientific work, retain original evidence and negative results. Do not tune
against a protected evaluation set or relabel exposed development data as
untouched evidence. A better-looking demo is not an accuracy or latency result.

## Write docs for the next reader

The root README introduces the app. `guide/` contains task-oriented guides and
technical references. Versioned contracts stay beside their schemas and
conformance artifacts; link to them instead of duplicating their definitions.

Keep application-facing pages usable in a source archive: use relative links to
included material, explain unfamiliar terms and avoid private paths, provider
credentials, local datasets or internal planning references. Private project
records remain separate from the public source boundary.

## Rights and release status

Project-authored source, tooling, documentation and synthetic fixtures use
[GNU GPL v3.0 only](../LICENSE), expressed as `GPL-3.0-only`. Dependencies retain
their own licenses. [NOTICE](../NOTICE) records attribution, scope and exclusions.

Contributors must have submission rights and disclose third-party material.
There is currently no contributor license agreement. The project license does
not grant rights to provider data, standards, papers, models, weights, datasets
or separately licensed coefficients.

Packages remain non-publishable while source-export, notices/SBOM, provider-rights
and release legal reviews are unfinished. The admitted offline Natural Earth
context retains its attribution; other external data stays outside source
archives unless separately admitted. Source licensing does not authorize data
redistribution, public alerting or scientific/operational claims.

For a source review, generate one locked Cargo software bill of materials (SBOM)
per workspace from the selected clean source revision. With the locked crates
already in Cargo's cache, use these commands.

```sh
cargo xtask provenance cargo-sbom root --output target/root.cdx.json
cargo xtask provenance cargo-sbom fuzz --output target/fuzz.cdx.json
cargo xtask provenance cargo-sbom gis-format-spike --output target/gis.cdx.json
```

Each deterministic JSON file records the lockfile digest, expected crate archive
checksums, declared licenses, local manifest paths and digests, and resolved
dependency edges. The graph spans all features, platform conditions, build
dependencies and development dependencies for the selected workspace. The output
directory must exist and each filename must be new.
[CycloneDX 1.6 JSON specification](https://cyclonedx.org/docs/1.6/json/).

Add `--verify-crate-cache` before `--output` to check the original cached `.crate`
archives against their locked SHA-256 values. This mode uses the registry cache
that corresponds to each package resolved by Cargo. It refuses missing or
changed archives before writing the SBOM and marks successful verification in
the output. Unpacked source and built binaries require separate verification.

Use uv 0.11.17 and the Python interpreter pinned in the reference workspace to
generate its locked offline research dependency inventory.

```sh
cargo xtask provenance python-sbom --output target/python-reference.cdx.json
```

The CycloneDX 1.5 output preserves uv’s dependency graph across all extras and
groups, records the original `uv.lock` and `pyproject.toml` digests, and lists
the locked URLs and expected SHA-256 values for wheels and source distributions.
The export uses the lock metadata without downloading distributions. Isolated
build requirements have exact versions in `pyproject.toml`. The optional
hash-checked build uses the original pinned build wheels in a local wheelhouse.
[Python package build instructions](../research/eew-reference/README.md#usage).
[uv export documentation](https://docs.astral.sh/uv/concepts/projects/export/).

Retain the exact source revision and output digests with the review. A complete
release review still requires artifact-specific inventories, other release
inputs, notice and source obligations, and signed provenance.

To verify an existing unprefixed Git source tar, supply the full commit object ID
and the original tar file.

```sh
cargo xtask provenance verify-source-tar COMMIT --archive PATH_TO_SOURCE_TAR
```

Use `--archive -` to read from a binary-safe pipe. The verifier compares the
original bytes with the local `git archive --format=tar` export for that commit,
including Git's configured export attributes. It returns the matched tar SHA-256,
length, commit, tree, and Git version. Review distribution rights, notices, and
release signatures separately.
