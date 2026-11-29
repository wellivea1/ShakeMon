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

## Qualified-count production/reference composition

The Rust `event-rich-qualified-count-candidate-development` command emits
version 2 observation ranges for each unselected method: operational state,
post-observation characteristic availability and noise updates. Version 1 results
remain readable by the offline join with detector readiness marked unrecorded.

Join hash-bound annual catalog/phase metadata to the actual observation ledger:

```text
uv run --offline --locked --all-extras python -m eew_reference.primary_development_join \
  --pilot-result /private/pilot/result.json --pilot-sha256 <sha256> \
  --phase-bindings /private/phase-bindings.json --phase-bindings-sha256 <sha256> \
  --output /private/new-join.json
```

The development binding identifies catalog and phase files plus their original
retrieval receipts and hashes. Exact network/station/location/channel identity
is required. Blank `--` locations retain their original form and normalize only
for joining. Phase timestamps use their own STP header origin and exact decimal
offset; catalog origin differences remain visible. Provider quality, onset,
polarity, original rows and unknown analyst/uncertainty fields are retained.
Nominal references are joined to sample intervals and recorded detector states.
Missing references and unreviewed candidates stay explicit; this tool performs
no phase picking, matching, false-pick classification or protected evaluation.

Run the authored waveform/StationXML fixture through the actual Rust exporter
and independent Python evaluator from this package directory:

```text
uv run --offline --locked --all-extras pytest tests/test_exp0017_profile_plan.py -k exp0018
```

The check reconstructs source ownership, native timestamps, metadata lineage,
warmup and reset state before opening the filtered candidate sidecar. It keeps
digital counts unscaled, distinguishes total valid samples from comparison
interval samples, and checks deterministic export, no-clobber behavior and
cleanup after diagnostic/result failures. The PNG diagnostics show raw counts,
both filtered series, residuals and eligibility.

The fixture substitutes authored corpus/review bindings only inside tests. It
does not run the registered natural-data experiment or establish Gate A,
detector accuracy or latency. Recorded fixture results are in
[VALIDATION.md](VALIDATION.md#qualified-count-composition--2026-09-05).

For inspectable natural-record development, the separate
`event-rich-qualified-count-development-export` example command accepts the
object root, receipt, configuration and its hash, development request and its
hash, and a new output directory. It verifies declared development stations,
channels and UTC days before header qualification and decoding. The output is
bounded to 80 MiB and explicitly identifies itself as a development export.
It uses the same production processing and typed frames as the frozen exporter.
Its small header inventory identifies the first record of each qualified profile
in configured object/record order, before waveform amplitudes are decoded.
New development exports default to version 2: subtract the first observed
integer count of each uninterrupted state segment, then apply the existing
causal filter. Each frame retains the anchor count and exact raw sample identity.
This assumes constant prehistory; it is not a pre-event mean or a physical unit.
The 150-sample warmup, qualification, resets and native timestamps stay explicit.
Append `zero_state` to select the version 1 initialization convention. The frozen
EXP-0018 command retains zero-state behavior.

New count bases and development manifests carry `miniseed_parser_identity`.
It participates in the basis content hash, and a decoder change clears causal
state and warmup with `decoder_identity_changed`. The evaluator checks every
basis against the declared decoder before reconstructing reference values.
Released bases/manifests without this additive field remain readable; their
decoder lineage is unknown rather than inferred. `zero_state` selects filter
initialization only; it does not select the legacy miniSEED decoder.

From this package directory, `eew-qualified-count-development-evaluate --help`
describes the matching independent evaluator. It verifies the manifest hash,
reconstructs the source/time/reset contract and SciPy reference, then opens the
candidate values. Optional hash-bound review criteria select reference-based
inspection windows. For version 2, the independent realization filters raw counts
with SciPy constant-prehistory SOS state and verifies every anchor against raw
ownership before candidate access. Version 1 exports remain readable. These
diagnostics remain bounded to 32 MiB and the result to
1 MiB. Development plots explicitly label the production and reference series.
Every invocation uses new output paths outside Git. Development permits
diagnosis and retries on its declared inputs; its outputs cannot be read as a
registered EXP-0018 run. A numerical pass still needs the applicable Gate A
development review before detector tuning.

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
| `gate_a_target_reference` | EXP-0011 hash-bound raw-record comparator with one bounded combined-transfer oracle |
| `gate_a_target_reference_audit` | EXP-0011 public synthetic and Rust-lineage contract audit |
| `gate_a_native_passband` | Preserved EXP-0012/0013 planners and evaluators plus the ADR-0077 composed typed Rust-to-Python public contract |

## Usage

```bash
uv sync --locked
uv run eew-reference-scenario --output build/scenario.json --viewer build/viewer.html
```

`--hash-only` prints just the canonical SHA-256, which is the cheapest way to
check that a change did or did not alter the vector.

Open `build/viewer.html` directly in a browser. It has the scenario inlined and
makes no network requests of any kind.

To reproduce the local research package, use uv 0.11.17 and the pinned Python
with the build requirements already cached. Set `SOURCE_DATE_EPOCH` to the same
source timestamp for each build.

```bash
export SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
uv build --offline --no-python-downloads --python 3.14.7 --out-dir build/dist
```

uv builds the wheel from the source distribution. The isolated builder and
its Python 3.12+ dependencies have exact versions in `pyproject.toml`.

For a hash-checked build, place the six original build wheels in a local
wheelhouse. Keep the same `SOURCE_DATE_EPOCH` and run:

```bash
uv build --offline --no-python-downloads --python 3.14.7 \
  --no-cache --no-index --find-links "/path/to/wheelhouse" \
  --build-constraints build-constraints.txt --require-hashes --out-dir build/dist
```

uv reads and verifies the original wheel bytes against
[build constraints](build-constraints.txt). Distribution review remains a
separate release step.

The source distribution and wheel carry the project [license](LICENSE) and
[notice](NOTICE). Keep these copies byte-identical with the root `LICENSE` and
`NOTICE` when editing the repository. Dependencies retain their own licenses.

The separately invoked EXP-0008 Gate-A Stage-2 tool has an exact optional
environment and is not installed by the default package profile:

```bash
uv sync --locked --extra gate-a-stage-two
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-stage-two --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-semantic-reference --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-reference --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-reference-fixture --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-contract-audit --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-target-reference --help
uv run --offline --locked --extra gate-a-stage-two eew-gate-a-record-target-reference-audit --help
uv run --offline --locked --extra gate-a-stage-two eew-exp0012-native-passband-plan --help
uv run --offline --locked --extra gate-a-stage-two eew-exp0012-native-passband-evaluate --help
uv run --offline --locked --extra gate-a-stage-two eew-exp0013-typed-native-passband-plan --help
uv run --offline --locked --extra gate-a-stage-two eew-exp0013-typed-native-passband-evaluate --help
uv run --offline --locked --extra gate-a-stage-two eew-exp0014-qualified-admitted-sample-plan --help
```

These commands accept only absolute, hash-bound inputs. Provider objects, the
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

EXP-0011 is a separately registered successor and does not reinterpret or
reuse any sealed EXP-0008/0009/0010 output. It preserves the EXP-0010 production
export, exact raw-record/source-sample mapping, uninterrupted segment topology,
response grids, natural limits, edge exclusions, and review rules. Its sole
change is the finalized offline oracle. On one exact
first-even default `scipy.fft.next_fast_len` grid at or above
`2 * segment_samples`, the oracle evaluates the complete ObsPy response and
independently evaluates the fourth-order 0.5 Hz high-pass, fourth-order 20 Hz
low-pass, and declared fixed residual delay. It constructs one exact NumPy
`rfftfreq` array, supplies that unchanged to ObsPy's
`get_evalresp_response_for_frequencies` and the independent target, forms
`target / response` only as one bounded combined transfer, sets DC to zero,
validates finite non-DC response and transfer bins, enforces real Nyquist
output, transforms once, and then applies the unchanged causal 65-tap
anti-alias filter. It does not use a water level, response prefilter, mean
removal, time taper, production coefficient, or production value, and it is
never a production fallback.

The original default-next-fast implementation remains reproducible as public
fixture v1. A public 257-sample counterexample showed why it cannot execute the
registered exact-grid contract: SciPy selects odd length 525, ObsPy evalresp
includes 50 Hz, and NumPy's odd RFFT ends at 49.904761904761905 Hz. The additive
correction is mandatory and selects even length 528 for that case. Fixture v2
binds correction 1 while retaining v1 and every earlier reader.

A second public counterexample shows why even length is necessary but not
sufficient for exact array equality. ObsPy's helper constructs frequencies with
`linspace`; NumPy constructs RFFT bins with `rfftfreq`. Across project-authored
native lengths 1–100,000, 344 of 1,197 distinct even fast lengths differ by
floating rounding, first at native length 7 and `nfft=14`. Correction 2 passes
the exact NumPy array directly to evalresp, uses no numeric grid tolerance or
interpolation, and is a third required registration input. Fixture v3 binds the
effective contract while retaining byte-reproducible v1 and v2 readers.

The committed EXP-0011 public audit covers all three registered response-root
families and impulse, step, passband, low/high-transition, and deterministic
broadband signals. All eighteen bounded-target comparisons pass the frozen
limits; the retained old-prefilter low-transition controls and every registered
response/target mutation control fail. Rust verifies that the shared
production hashes remain identical to the ADR-0050 vectors, while the existing
Rust-generated EXP-0010 fixture retains the exact record/sample and segment
contract. This is synthetic/component evidence only and authorizes no private
or operational claim.

Numerical success still leaves physical review pending and does not authorize
detector selection, latency, warning-time, or operational claims.

EXP-0012 is a new, narrower detector-input strategy rather than another
interpretation of the failed full-response lineages. Its planner reads bounded
miniSEED headers and hashes but no amplitudes, then freezes exact record,
segment, and candidate-sample topology. The Rust exporter independently runs
the production miniSEED, StationXML scalar-sensitivity, component, health, and
causal 0.5-20 Hz passband seams. Production schema 2 compactly retains exact
owner and comparison runs, including zero-valid warmup/reset frames, while
omitting raw provider values. The evaluator independently decodes each raw
record with ObsPy, applies the exact StationXML sensitivity and SciPy causal
sections, and checks both registered 100 Hz vertical streams.

The evaluator also creates the frozen private review selection atomically:
lowest/highest five-percent-trimmed reference-output RMS minutes outside the
three catalog contexts, all three predeclared contexts at both stations, and
every reset through its first post-warmup recovery. Review plots are blinded to
the candidate name and remain private, hash-bound, no-clobber, and inside the
combined 128 MiB cap. Even numerical success remains insufficient pending human
impulsive/emergent morphology review. Nothing here claims full response
removal, broadband physical velocity, detector accuracy, latency, warning
capability, protected comparison, or operational qualification.

EXP-0012 closed without a production artifact because its preregistered
same-velocity unit contract contradicted the already versioned GSC acceleration
metadata. EXP-0013 is a separately registered successor; it neither repairs nor
reuses that attempt. Its public project-authored fixture exercises two isolated
100 Hz paths: acceleration (`M/S**2` to `COUNTS`) for the GSC-like strong-motion
stream and velocity (`M/S` to `COUNTS`) for the PASC-like broadband stream. The
planner binds that per-stream unit map into its value-free plan hash, the Rust
exporter preserves it on every stream, and the independent evaluator refuses
unit swaps, implicit integration or differentiation, shared cross-unit state,
and cross-unit amplitude comparison. Passing this public contract is only
synthetic/component evidence; it does not establish natural-waveform
suitability, acceleration/velocity equivalence, detector or picker accuracy,
latency, warning capability, or operational qualification.

ADR-0077 closes the public composition gap before any distinct successor may
be registered. Generate a fresh, self-contained fixture outside every Git
worktree, then evaluate it into a new result file:

```bash
cargo run --locked -p eew-core --example gate_a_coverage -- \
  event-rich-adr0077-public-fixture /absolute/new/bundle
uv run --offline --locked --all-extras \
  eew-adr0077-typed-reference-fixture \
  --fixture-root /absolute/new/bundle \
  --output /absolute/new/result.json
```

The Rust generator exercises the actual typed production planner/exporter over
project-authored StationXML plus 512-byte miniSEED 2 Steim-2 big-endian
multi-frame and INT16 big-endian records. The exact framing now matches the
cited EarthScope libmseed 3.5.4 differential cases. Its manifest binds every
input, the admitted integer sample/time boundary, and the production artifact.
The Python evaluator reads
those exact raw records with locked ObsPy, fails on decoder warnings,
independently parses StationXML sensitivity and units, recomputes the typed
scalar and causal SciPy filter with reset lineage, and requires an identity
metric to pass and a frozen perturbation to fail. Both commands are bounded,
deterministic, and no-clobber. The fixture contains no provider or private data
and cannot establish natural-waveform suitability, universal miniSEED
equivalence, response removal, detector selection, latency, warning capability,
or operational qualification.

EXP-0014 begins with a separate value-free gate. The Rust
`event-rich-exp0014-profile-preflight` subcommand inspects immutable object
identities and bounded miniSEED headers only; it does not call the waveform
sample decoder or emit amplitudes. Unknown or unqualified records produce a
complete `insufficient_evidence` artifact. The EXP-0014 planner then requires
that exact passing artifact in the same fresh outside-Git parent, independently
recomputes the qualified header topology with locked ObsPy in header-only mode,
and binds both views into its plan. The distinct production command emits a
manifest plus separated admitted-integer/reference-input and candidate-value
sidecars. The evaluator freezes its independent topology, StationXML scalar,
and SciPy filter hashes before reading candidate values. None of these contracts
is natural-waveform or warning evidence by itself.

EXP-0015 adds a separate Rust-only observed-header inventory command,
`event-rich-exp0015-observed-miniseed-header-profile-inventory`. It uses the
same strict no-amplitude inspector to aggregate every normalized profile field,
count, and deterministic record assignment. Every failure, including entries
beyond the bounded retained sample, contributes to a separate domain hash; a
duplicate or non-increasing record start fails closed. It never invokes the
sample decoder or reads StationXML or catalogs, and its bounded atomic output
cannot qualify a profile or establish DSP, detector, latency, warning, or
operational behavior. Private use still requires an immutable registration, a
separately merged execution binding, and an outside-Git no-clobber output.

## Gates

### Prospective WT-6 scorecard

Use the scorecard to count zero or negative warning times for one frozen,
registered prospective run. Supply the four original files and the SHA-256
identities retained by the reviewers. Keep scope, run, outcomes, and the fresh
output path outside Git worktrees. The registration may live in the project’s
private registration directory.

```bash
uv run --offline --locked python -m eew_reference.prospective_scorecard \
  --registration /absolute/private/registration.json --registration-sha256 "$registration_pin" \
  --scope /absolute/run/scope.json --scope-sha256 "$scope_pin" \
  --run /absolute/run/sealed-run.json --run-sha256 "$run_pin" \
  --outcomes /absolute/adjudication/outcomes.json --outcomes-sha256 "$outcomes_pin" \
  --output /absolute/report/new-wt6-scorecard.json
```

| Input | What it binds |
| --- | --- |
| `eew.gate-registration/1` | Frozen WT-6 class S registration for the prospective-only `eew-prospective-wt6` v1 workflow. The two registered slice IDs are `all_evaluated_sites` and `opportunity_conditioned_sites`. |
| `eew.prospective-wt6-scope/1` | The registration's corpus manifest digest pins the exposure, monitored site roster, threshold, oracle, clock assessment and uncertainty bound, matching margins, capture activation, provider/station inventory, and separate custody identities. |
| `eew.prospective-wt6-run/1` | The run custodian seals the candidate identities, registration and scope pins, complete monitor evidence for each enrolled site, and observed reference-client presentations. |
| `eew.prospective-wt6-outcomes/1` | The outcome adjudicator binds the registration and exact sealed run. The outcome census includes one case per independently adjudicated event and enrolled site. First outcome access follows the run seal. |

All timing records retain an observation role, evidence class, clock assessment
digest, original clock ID and nanosecond stamp, UTC offset, total uncertainty,
and source digest. Presentations require `observed_client_presentation`.
Adjudication uses `adjudicated_event_origin`, `observed_site_threshold`, and,
when available, `recorded_packet_availability` under the registered oracle.
The registered clock assessment must cover those conversions. The command
rejects unknown or mixed provenance, authored timing, ambiguous match windows,
and incomplete monitoring or site census before counting. This profile
requires uninterrupted coverage of every registered site across the exposure.
It accepts up to 64 sites, 4,096 presentations, and 4,096 event/site outcomes.

The scorecard associates presentations by site and the frozen margins around
independently adjudicated origin time. It uses the first observed presentation
for measured lead time. It reports threshold opportunities, measured
nonpositive and positive leads, sign-uncertain cases, and cases without an
observed presentation. The definite-sign denominator includes every measured
positive and nonpositive lead. The opportunity-conditioned slice requires
the entire oracle-lead interval to be at least three seconds. Cases without
enough evidence for that condition retain their disposition in the detailed
output. Presentations outside adjudicated windows have a separate count.

Reviewers supply the identity of the canonical registration committed before
access, independently retain the other file identities, and verify the original
activation, inventory, monitor evidence, clock assessment, oracle and
adjudication before scoring. The command verifies the four pinned files and
their chain of custody declarations. Referenced observations and claims of
real field operation require that separate review. The result records a
sentinel comparison in `eew.prospective-wt6-scorecard/1`. A formal gate result,
public qualification and false-alert rates each require their own evidence.

For a controlled exercise, set `controlled_fixture` to true in scope, run,
and outcomes and add `--exercise`. Output carries
`synthetic_fault_injection` and `exercise_counts`. The CLI tests contain the
exact four document shapes and an example with a late presentation, an
uncertain lead sign, and a missing presentation. Run them with
`uv run --offline --locked --all-extras pytest tests/test_prospective_scorecard.py`.

### Reference quality checks

The automated reference-quality environment pins CPython 3.14.7 in
`.python-version`, uv 0.11.17 in CI, and the runtime and development dependency
artifacts in `uv.lock`.
Populate that exact environment once while network access is available:

```bash
uv sync --locked --all-extras
```

The self-contained quality gate then runs without network access and deliberately
excludes only the test that requires the caller-supplied exact FDSN StationXML
1.2 XSD:

```bash
uv run --offline --locked --all-extras ruff format --check .
uv run --offline --locked --all-extras ruff check .
uv run --offline --locked --all-extras mypy --strict src/eew_reference tests
uv run --offline --locked --all-extras pytest -m "not requires_fdsn_stationxml_xsd"
```

From the repository root, `cargo xtask python` runs that same network-free gate,
and `cargo xtask ci` includes it. The self-contained suite excludes the separate
exact-schema test. To run that gate, set
`EEW_FDSN_STATIONXML_1_2_XSD` to the absolute path of the exact FDSN
StationXML 1.2 XSD and run all tests:

```bash
uv run --offline --locked --all-extras pytest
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
