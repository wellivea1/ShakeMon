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
| `gate_a_stage_two` | hash-bound offline ObsPy/SciPy response and natural-record comparator |
| `gate_a_semantic_reference` | EXP-0009 value-free semantic-sample planner and comparator |
| `gate_a_record_reference` | EXP-0010 raw-record/source-sample planner, fixture evaluator, and comparator |
| `gate_a_contract_audit` | ADR-0050 public-only production/finalized-reference stage-contract audit |

## Usage

```bash
uv sync --locked
uv run eew-reference-scenario --output build/scenario.json --viewer build/viewer.html
```

`--hash-only` prints just the canonical SHA-256, which is the cheapest way to
check that a change did or did not alter the vector.

Open `build/viewer.html` directly in a browser. It has the scenario inlined and
makes no network requests of any kind.

The separately invoked EXP-0008 Gate-A Stage-2 tool has an exact optional
environment and is not installed by the default package profile:

```bash
uv sync --locked --extra gate-a-stage-two
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-stage-two --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-semantic-reference --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-reference --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-reference-fixture --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-contract-audit --help
```

Both commands accept only absolute, hash-bound inputs. Provider objects, the
Stage-1 authorization, the derived production export, each private result, and
review plots must remain outside every Git worktree. The registered
configuration, criteria, and EXP-0009 registration may be versioned, but no
waveform amplitude array or local path is emitted into an aggregate result.

EXP-0009 does not reinterpret the failed EXP-0008 exact timestamp join. Its
separate Rust export carries the value-free ADR-0036 timing basis for each
candidate frame. The Python evaluator first reads miniSEED headers only, freezes
all mappings from `(FDSN, window index, output index)` to native index `2j`, and
then begins the unchanged ObsPy/SciPy response and filtering chain. The private
result retains both timestamps and the signed precision residual for every
target. It never fits a lag, interpolates a value, shifts a fractional grid, or
relabels a timestamp. Any missing, duplicate, ambiguous, or outside-precision
mapping produces `insufficient_evidence`.

EXP-0010 preserves the exact raw miniSEED record and source sample that
production consumed. It walks, hashes, and header-decodes each 512-byte record,
freezes every `(interval, FDSN, raw-record SHA-256, source index)` mapping, then
decodes amplitudes and processes each explicit uninterrupted segment once.
Transport record boundaries do not reset response/filter state, and a
whole-object ObsPy trace start can never stand in for a later record's time.
The original EXP-0010 registration and its narrow ADR-0049 correction are both
mandatory hash-bound inputs; the correction restores only the inherited
EXP-0008/0009 response-grid cardinalities.

EXP-0010 later closed at its registered numerical failure: exact raw-record/
sample mapping, state topology, zero best lag, and all response grids passed,
but none of the fourteen natural channel/axis/station comparisons met every
frozen waveform-agreement limit. The ADR-0050 audit does not reopen that result.
It uses only project-authored signals to exercise the three registered bounded-
full root families, causal streaming/reset and validity edges, resampling, and
oblique orientation. Its isolated counterexample is the finalized reference's
permanent 0.25/0.4/22/25 Hz spectral taper: low-transition comparisons fail
when that extra taper is present and pass when it is absent. This establishes a
value-independent contract divergence, not that either side is physically
authoritative or that the divergence caused any private EXP-0010 value.

Numerical success still leaves physical review pending and does not authorize
detector selection, latency, warning-time, or operational claims.

## Gates

```bash
uv sync --locked --extra gate-a-stage-two
uv run --extra gate-a-stage-two ruff format --check .
uv run --extra gate-a-stage-two ruff check .
uv run --extra gate-a-stage-two mypy --strict src/eew_reference tests
uv run --extra gate-a-stage-two pytest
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
The default package depends only on NumPy at run time. The exact
`gate-a-stage-two` extra pins NumPy, SciPy, and ObsPy for the registered offline
comparison; those packages never enter the production runtime.
