# `eew-reference` — offline reference models and deterministic vectors

This package is an **offline comparison and contract tool** for the experimental
earthquake early-warning project. It exists so the Rust production path has an
independent implementation to check itself against, and so the map/replay client
can be built against a frozen, redistributable fixture before any real product
exists.

It is **not** authoritative production code, it is **never** called from the
real-time path, and it is **not** a calibrated model of anything.

```text
EXPERIMENTAL REPLAY / RESEARCH SOFTWARE
NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE
DO NOT USE FOR PROTECTIVE ACTION
```

## Layout

| Module | Contents |
| --- | --- |
| `canonical` | deterministic JSON encoding and SHA-256 hashing |
| `geometry` | spherical regional geometry and local plane offsets |
| `grids` | bounded regular EPSG:4326 grid with declared row/column order |
| `fault` | rectangular fault discretization, patch identity, rupture onset |
| `arrivals` | point-source and finite-fault P/S arrival-time fields |
| `dsp` | Butterworth design, causal and zero-phase filtering, matrix exponential |
| `measures` | PGA, PGV, CAV, Arias intensity, 5%-damped pseudo-spectral acceleration |
| `intensity` | Worden (2012) MMI and finalized JMA instrumental intensity |
| `fields` | source prediction, observation update, direct nowcast, named envelope |
| `injection` | twelve deterministic fault-injection operations with an audit ledger |
| `sources` | source revisions, magnitude states, event hypotheses |
| `scenario` | the deterministic project-authored visualization vector |
| `viewer` | generator for the self-contained, dependency-free HTML viewer |

## Usage

```bash
uv sync --locked
uv run eew-reference-scenario --output build/scenario.json --viewer build/viewer.html
```

`--hash-only` prints just the canonical SHA-256, which is the cheapest way to
check that a change did or did not alter the vector.

Open `build/viewer.html` directly in a browser. It has the scenario inlined and
makes no network requests of any kind.

## Gates

```bash
uv sync --locked
uv run ruff format --check .
uv run ruff check .
uv run mypy --strict src/eew_reference
uv run pytest
```

Regenerate the vector twice and compare the hashes; they must be identical.

## What these models are for

* generating redistributable UI fixtures;
* comparing independent Rust implementations;
* pinning units, coordinate conventions, row order, timing, and revision
  semantics;
* testing point-source versus finite-fault arrival behavior;
* exercising uncertainty, support, staleness, and extrapolation display states;
* producing deterministic failure scenarios.

## What they are not

They do not establish, and must never be cited as:

* a calibrated Southern California ground-motion model;
* a reproduction of USGS ShakeMap;
* an implementation of JMA PLUM;
* natural-event detector, picker, or location accuracy;
* suitability for public warning or protective action.

The attenuation relation in `fields.SyntheticAttenuation` is **project-authored
and deliberately synthetic**. It carries no regional validity. It exists to make
the plumbing testable, and selecting a real development baseline is a separate,
registered decision.

See [`VALIDATION.md`](VALIDATION.md) for what was actually checked, how, and
what remains unverified.

## Licensing

Project-authored code in this package is GPL-3.0-only, matching the repository.
The package depends only on NumPy at run time.
