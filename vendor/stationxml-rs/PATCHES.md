# Local patches to `stationxml-rs`

## Provenance

| Item | Value |
| --- | --- |
| Upstream crate | `stationxml-rs` |
| Upstream version | `0.2.4` (exact, from crates.io) |
| Upstream licence | Apache-2.0 (retained verbatim in `LICENSE`) |
| Upstream `src/**/*.rs` digest | `b2c72e53712d39df8950ea6923b0215b23dd8e7a0ccb9da37860fc551ae956b2` |
| Local patch identities | `fdsn-cardinality-and-optionality/1`, `maintained-utc/1` |

The digest above is the SHA-256 of the sorted per-file SHA-256 listing of the
unmodified upstream `src` tree, recorded so the patch can be re-derived against
a known base.

## Why this is vendored

### Maintained UTC implementation (2026-11-17)

[RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543) marks all
`chrono` versions unmaintained. The local binding now
uses the workspace's existing `time` 0.3.55, with no new advisory exception.
`UtcDateTime` is the inventory's date value: it keeps its existing RFC3339 JSON
strings, UTC offset normalization, automatic 3/6/9 fractional precision, and
whole-second XML writer output. A separate leap marker preserves the old raw
decoder's spelling and numeric fold; production modern metadata admission still
refuses leap seconds and excessive precision. Timezone-free UTC assumptions
remain the selected caller profile's explicit convention.

The date implementation changed; original XML bytes, released metadata epochs,
parser identities and scientific acceptance policies do not. The compatibility
matrix was checked against `chrono` before replacement, including pre-1970 and
year-9999 epochs, offsets, nanoseconds, leap spelling and invalid fields. STP
calendar construction uses the same maintained stack and retains its independent
Python reference. UTC conversions outside the supported calendar return an error.

Upstream licence/provenance above is unchanged. This adds a local maintained-UTC
patch to the existing cardinality/optionality changes below.
Standalone vendor test fixtures now express the existing optional fields and
channel-type list; their original numerical assertions and roundtrips remain.

Real SCEDC StationXML 1.1 exposed two structural mismatches between the FDSN
schema and the upstream model. Both cause the decoder to reject valid provider
documents before any scientific metadata is admitted.

### 1. `Channel/Type` is repeatable

FDSN declares `Channel/Type` with `maxOccurs="unbounded"`. Upstream modelled it
as a single `Option<String>`.

### 2. `Azimuth`, `Dip`, and the sample-rate group are optional

FDSN declares `Channel/Azimuth`, `Channel/Dip`, and the sample-rate group with
`minOccurs="0"`. Upstream modelled all three as required scalars.

This is not a rare edge case: **135 of the 580 channels in the real
`CI_GSC.xml` omit `Azimuth`**, all of them state-of-health channels such as
`ABT` with types `CONTINUOUS` and `HEALTH`.

## Why a source-document transform was not used instead

An earlier attempt projected the provider document into a form the upstream
decoder would accept, omitting surplus `Type` elements. That approach is
structurally incapable of fixing the second defect: a projection can *remove*
elements the decoder mishandles, but it cannot supply a field the decoder
wrongly requires and the document legitimately lacks. Adding a fabricated
azimuth or sample rate would corrupt the metadata and could make a non-seismic
health channel look eligible for waveform processing.

The projection was therefore removed (public PR #17) and the model is repaired
here instead.

## Patch contents

The patch is confined to schema correctness. No behaviour, API ergonomics, or
formatting is changed beyond what propagating optionality requires.

| File | Change |
| --- | --- |
| `src/fdsn/types.rs` | `azimuth`, `dip`, `sample_rate` become `Option<FdsnFloatValue>`; `channel_type` becomes `Vec<String>` |
| `src/inventory.rs` | public `Channel::azimuth`, `dip`, `sample_rate` become `Option<f64>`; adds `channel_types: Vec<String>` |
| `src/fdsn/reader.rs` | carries absence through instead of unwrapping a required value; passes declared types |
| `src/fdsn/writer.rs` | emits `Azimuth`, `Dip`, `SampleRate` only when present; writes all declared types |
| `src/builder.rs` | keeps the ergonomic `f64` setters and wraps at construction |
| `src/sc3ml/reader.rs` | wraps values SC3ML always supplies |
| `src/sc3ml/writer.rs` | substitutes `0.0` where the SC3ML schema requires a concrete value |

Every edited site carries a `LOCAL PATCH` comment.

### One deliberate asymmetry

`src/sc3ml/writer.rs` substitutes `0.0` for an absent azimuth, dip, or sample
rate, because the SC3ML schema requires those values and this crate must still
emit a well-formed document. That substitution is confined to the SC3ML writer
and does not travel back into FDSN output or into the inventory model: an
absent FDSN value stays absent everywhere it is read. This project does not use
the SC3ML path.

## Upstream reporting

These are upstream defects, not project-specific needs. They should be reported
to the crate author with the failing real-document case. Vendoring is the
interim measure that lets real metadata admission proceed; it is not intended
as a permanent fork.
