# Validation and limitations

_Last updated: 2026-09-05._

This document records what was actually executed, what it established, and what
remains unverified. A check is listed as passing only if it ran.

## Qualified-count composition — 2026-09-05

Evidence class: project-authored synthetic/fault tests. The EXP-0018 production
export and independent evaluator ran on authored miniSEED and StationXML under
Windows x86_64 MSVC, Python 3.14.7, NumPy 2.5.2, SciPy 1.18.0 and ObsPy 1.5.0.
The focused command in [README](README.md#qualified-count-productionreference-composition)
passed all nine selected tests. Earlier environment/results below remain their
original snapshots.

Both fixture streams produced 1,138 filtered samples across six segments:
238 warmed-up samples, of which 138 were inside the comparison intervals.
Each stream recorded six explicit resets, five subsequent visible reset frames,
and zero remaining tracked streams. Maximum compared absolute error was
7.134e-12 counts, normalized RMSE 1.115e-14, best lag zero samples, and zero
samplewise tolerance violations under the existing 5e-9 + 5e-12 * abs(reference)
tolerance. These are fixture agreement results, not natural-signal accuracy.

The run produced five 960x720 indexed PNG diagnostics totaling 105,364 bytes;
one reset diagnostic was visually inspected. All output artifacts totaled
235,900 bytes. Injected PNG-cap, result-serialization and result-write failures
removed partial outputs and left input artifacts unchanged. Deterministic
export and refusal to overwrite existing output also passed.

The tiny fixture remains below the registered natural-data sample floor, so its
evaluator verdict is `insufficient_evidence`. No natural Gate A/C1, protected
evaluation, detector selection, physical-amplitude or latency claim follows.

## 1. Environment

| Item | Value |
| --- | --- |
| Platform | `x86_64-pc-windows-msvc` |
| Python | 3.14.5 (floor declared as 3.12) |
| NumPy | 2.5.2 |
| SciPy Stage-2 extra | 1.18.0 |
| ObsPy Stage-2 extra | 1.5.0 |
| Resolver | `uv` 0.11.17, `uv.lock` committed |

The declared floor is 3.12 rather than 3.11 because the NumPy 2.5 type stubs use
`type` statements that `mypy` only accepts from 3.12. Claiming 3.11 would assert
support that was not, and could not be, type-checked here.

## 2. Gates executed

| Gate | Result |
| --- | --- |
| `uv sync --locked --extra gate-a-stage-two` | pass |
| `uv run --extra gate-a-stage-two ruff format --check .` | pass, 29 files |
| `uv run --extra gate-a-stage-two ruff check .` | pass |
| `uv run --extra gate-a-stage-two mypy --strict src/eew_reference tests` | pass, 27 files |
| `uv run --extra gate-a-stage-two pytest` | pass, 210 tests |
| Double vector regeneration | byte-identical |

Regeneration was confirmed two independent ways: the canonical hash reported by
the tool, and `sha256sum` over the written file bytes.

```text
canonical scenario SHA-256
  9faaecccc71eae7a4ed06fb97a20c3e2563fd53a3cabc155f40880b15adb8b66

file-bytes SHA-256 (build/scenario.json, 266276 bytes)
  aba7e2a27e1552c8749f68fd91de34a949040d9aa38fa07966cb6150f5f19b06
```

### Canonical-hash lineage

The internal planning record lists a historical canonical hash from the
preparation environment:

```text
629a50e8a0dd2bdb28eb787c3c3e5b3572e8adeda3fd6c5a4d569027968224de
```

That value is **not** retained. This is a reconstruction from the accepted
contracts rather than a port of the prior code — the prior package was never
committed to the public branch, and no handoff artifact was present on this
machine to reapply. The scenario also legitimately changed: the frozen elapsed
time moved from 12.0 s to 7.5 s so that the rupture is genuinely partial at the
capture instant. At 12.0 s every patch of the 40 km fault had already ruptured,
which left the UI nothing partial to display. The historical hash is preserved
here as lineage only.

## 3. Independent numerical validation

These checks were written against independent formulations, not against the
implementation, so an implementation error cannot satisfy them by agreeing with
itself.

### 3.1 Filters

Frequency response was measured by driving real sinusoids and reading the
settled tail, rather than by inspecting coefficients.

| Check | Result |
| --- | --- |
| Lowpass gain at cutoff, orders 1–6 | −3.0103 dB |
| Highpass gain at cutoff, orders 1–4 | −3.0103 dB |
| Bandpass gain at both edges | −3.0103 dB |
| Passband gain | 1.000000 |
| Order-2 coefficients vs closed-form biquad | exact to 1e-12 |
| Zero-phase symmetry residual | 1.7e-17 |

The project-authored sensitivity/passband contract fixture additionally runs
integer miniSEED through StationXML scalar-sensitivity normalization, component
assembly, health assessment, and the native-rate causal passband analyzer. Its
two contiguous 100 Hz windows preserve SciPy state; a skipped window forces an
explicit zero-state reset. The fixture deliberately applies no full response
removal, resampling, or orientation and makes no natural-waveform, detector,
phase-pick, latency, or warning claim.

Stopband bounds are derived from the analog Butterworth magnitude response at
the test frequency rather than from a fixed threshold, because a fixed threshold
would pass or fail purely as a function of filter order.

**Defect found and fixed during validation.** The first implementation paired
prototype poles positionally. For orders above two, adjacent Butterworth poles
are not conjugates, so each section carried complex coefficients whose imaginary
parts were then silently discarded by the real cast. Order 2 passed because its
two poles happen to be conjugates. The measured order-4 lowpass reached −38 dB
at its own cutoff instead of −3 dB. Poles are now grouped into true conjugate
pairs, with lone real poles handled as first-order sections.

A second defect surfaced immediately after: first-order sections divided by
zero, because the polynomial padding placed the denominator's leading
coefficient in the wrong slot. Gain normalization now runs on the true unpadded
polynomials, and padding is applied afterward in the `z^-1` convention the
biquad evaluator expects.

### 3.2 Oscillator and engineering measures

| Check | Result |
| --- | --- |
| PSA vs independent RK4 integration, T = 0.3/1.0/3.0 s | agrees to ≤ 1.2e-3 relative |
| PSA as period → 0 vs PGA | converges (46.041 vs 46.065) |
| CAV on a constant series vs closed form | exact to 1e-9 |
| Arias intensity vs closed form | exact to 1e-9 |
| PGV of a sinusoid vs analytic `A/ω` | agrees to ~1e-3 relative |

The oscillator uses an exact first-order-hold discretization built with the
augmented-matrix (van Loan) method, which is exact for a linearly interpolated
sampled input. The RK4 comparison integrates the same differential equation with
twenty substeps per sample and is itself approximate; agreement at the 1e-3
level is therefore a check on both.

**Defect found and fixed during validation.** `integrate_to_velocity`
originally applied a full linear detrend to the acceleration before integrating.
A linear trend in acceleration integrates to a quadratic drift in velocity,
which the subsequent linear velocity detrend cannot remove; measured PGV was
1.65× the analytic value. Only the mean is now removed pre-integration, which is
also standard strong-motion practice, and the linear detrend is applied to the
resulting velocity.

### 3.3 Intensity

The Worden (2012) coefficients were checked against widely published ShakeMap
anchor amplitudes rather than assumed:

| Anchor | This package | Published table |
| --- | --- | --- |
| PGV at MMI 6.0 | 9.642 cm/s | ~9.6 cm/s |
| PGA at MMI 6.0 | 11.55 %g | ~11–12 %g |

The two branches of each relation are continuous to within 0.006 MMI at the
breakpoint. That small step is an artifact of the published coefficients being
rounded, and is asserted as a bound rather than smoothed away.

JMA instrumental intensity was checked analytically on a pure 1 Hz sinusoid: the
filter weight, the level exceeded for a cumulative 0.3 s within a `|sin|`
envelope, and the resulting `a0` agree to 2.8e-4 relative. A tenfold amplitude
increase raises the intensity by exactly 2.000000, as `I = 2 log10(a0) + 0.94`
requires. Three equal components combine as `sqrt(3)` times one component. All
seventeen class boundaries of the ten-degree scale are asserted.

### 3.4 Viewer

Structural validation confirms that every scenario field the viewer's JavaScript
reads exists in the generated payload, that every DOM id the script touches is
present in the document, that each product kind offered by the layer selector
has a matching grid, that the document contains no external `http`/`https`
references, and that the inlined payload cannot terminate the script element.

### 3.5 EXP-0008 Gate-A Stage-2 implementation

The public offline comparator was validated without opening the registered
private Stage-2 production values. Its 33 focused synthetic/fault-injection
tests cover:

* exact scalar and three-component time-lag metrics, including sample-floor,
  negligible-reference, zero-variance, shifted, and non-finite behavior;
* the positive registered fractional-delay sign and exact integer-delay case;
* immutable package, response, natural-record, review-slice, threshold, and
  claim criteria;
* strict JSON, hash, path, no-clobber, Git-worktree, aggregate-privacy, atomic
  diagnostic-directory, and combined 256 MiB artifact boundaries;
* exact production validity suffixes, interval edge reproduction, frame-scoped
  execution timing bases, exact reference selection on production timestamps,
  canonical cross-language SHA-256 text identities, exact integer Unix-
  nanosecond production timestamps, Stage-1 lineage mutation, all three
  predeclared event reviews, first recovery, and a six-panel private stream/
  canonical review artifact;
* a synthetic unit evalresp stand-in whose response/corrected-transfer grids
  pass at identity and fail after a deliberate response perturbation.

The paired Rust production exporter also passed all 22 `gate_a_coverage`
example tests in debug and release profiles. Its Stage-2 fixture retains one
static correction/resampling design per stream while shifting every stream's
second-interval output phase by one nanosecond and retaining the exact timing
basis on every exported channel frame. Three direct Rust unit tests
establish that the admitted StationXML response grid is deterministic,
normalized at an explicit 1 Hz anchor even when sensitivity is anchored at
10 Hz, and rejects a changed response-stage hash or non-finite frequency.
The serialized synthetic exporter contract additionally traverses every
`*_sha256` field and requires canonical lower-case hexadecimal or an explicit
null, and every `*_utc` field must be exact integer Unix nanoseconds or an
explicit null. These checks prevent Rust tuple hashes and hand-authored text
timestamps from drifting across the Python boundary.
Workspace Clippy with every target/feature and warnings denied passed.

This section's implementation checks are registered synthetic/fault-injection
evidence. A later exact-bound private EXP-0008 run completed as historical
scientific replay without a latency claim: all six response grids passed, but
the frozen exact timestamp join produced zero natural-record matches for every
channel and canonical axis. EXP-0008 and Gate C1 therefore closed at
`insufficient_evidence`; no detector selection or warning claim was authorized.
No private amplitude, plot, or reconstructive provider payload is included here.

### 3.6 EXP-0009 semantic-sample successor implementation

EXP-0009 is a distinct registered successor to the completed, insufficient-
evidence EXP-0008 exact-join lineage. It does not reinterpret or reuse the old
private Stage-2 artifact. Its public implementation was validated without
opening any private waveform or Stage-2 value.

The 25 focused Python tests cover every registered pre-access case:

* exact, positive/negative within-precision, exact-boundary, one-nanosecond-
  outside, and half-period residual behavior;
* fixed 100-to-50 Hz index projection, wrong-rate/factor rejection, duplicate
  candidates, discontinuous-segment locality, and first/last output samples;
* miniSEED record-packetization and input-permutation invariance;
* frame-local phase and precision changes;
* amplitude mutation leaving the value-free plan hash unchanged;
* immutability of the EXP-0008 exact-join identities;
* no-clobber output and the combined 256 MiB artifact cap;
* exact frozen-registration validation, cross-stream isolation, typed source-
  timing failures, mapping completeness as a verdict precondition, and a
  compact-mapping evidence-size invariant that preserves artifact-cap headroom.
* station-local candidate timestamp selection even when streams have disjoint
  output grids, and exclusion of the frozen invalid warm-up prefix from the
  semantic target set.
* unequal overlapping miniSEED traces remaining distinct and therefore
  ambiguous under identical header-only and full-decode topology.

The evaluator performs a header-only pass across all six streams before the
first amplitude decode. It freezes a domain-separated plan hash, then verifies
that the later full decode has exactly the planned segment grid before invoking
the one shared EXP-0008/0009 ObsPy/SciPy response and filtering chain. The
private result retains each target's production timestamp, independently
decoded reference timestamp, signed residual, allowance, segment identity, and
mapping status in a compact dictionary-coded row format. No waveform amplitude
is an input to alignment, and no interpolation, fractional grid shift, fitted
lag, timestamp relabeling, or selected exclusion exists.

The paired Rust exporter passed all 22 `gate_a_coverage` example tests in both
debug and release profiles. The legacy `/7` export remains byte-contract
separate and omits semantic timing; the new `/8` export has a distinct schema,
identity, hash domain, and environment-selected output path. Its tests traverse
every semantic channel frame and verify the ADR-0036 timing basis, native count,
2:1 index factor, retained slice observations, signed residual arithmetic, and
precision allowance arithmetic. The synthetic export also caps semantic timing
overhead at 32 MiB relative to its immutable `/7` counterpart.

The repository-wide `cargo xtask ci` gate also passed after these changes:
1,400/1,400 Rust tests, doctests, all-feature documentation, workspace and fuzz
Clippy with warnings denied, dependency policy checks, 28,107 deterministic
fuzz-smoke cases, typo/workflow/TOML checks, and the Python gates above. The
separate completion-status audit returned its expected checkpoint exit because
26 required matrix rows remain partial and 50 remain unimplemented; it reported
zero invalid or stale rows.

This remains registered synthetic/fault-injection and component evidence only.
The first exact-bound private attempt ended as an invalid engineering attempt
before any metric or scientific verdict was emitted: the evaluator's pre-metric
mapping invariant rejected a stream because semantic targets had been filtered
against a stale station-local candidate set. No result or diagnostic artifact
was created and no private value was inspected. The subsequent implementation
audit also found that semantic targets included each channel's invalid warm-up
prefix rather than its frozen valid suffix. Both defects now have direct
regression coverage. The sealed production artifact from that attempt is not
eligible for reuse; a scientific result requires a newly merged public commit,
a separately merged replacement execution binding, and a completely fresh
no-clobber private run without network access.

After that target-set correction and replacement binding merged, a fresh
exporter again completed atomically, but the evaluator stopped before metrics
with `reference amplitude decode disagrees with header-only plan`. It emitted no
aggregate or diagnostics, and no private value was inspected. Public-source
inspection found that the supposedly header-only trace selector called ObsPy's
cleanup merge: overlap cleanup compares waveform arrays, while head-only traces
carry no arrays, so the planned and decoded segment topology can differ. The
selector now preserves and deterministically orders the immutable trace-header
topology instead. Overlaps remain separate, causing an explicit ambiguous-
mapping verdict rather than a value-dependent merge. This correction again
requires a new public merge, additive internal binding, and entirely new private
parent; neither sealed production artifact is reusable.

### 3.7 EXP-0010 raw-record/source-sample successor implementation

EXP-0010 is a new pre-access lineage under ADR-0048. It does not reinterpret
EXP-0009 or reuse either prior sealed production artifact. Its reference key is
the exact interval, FDSN stream, SHA-256 of one complete raw miniSEED record,
and source sample index. The implementation walks and hashes every exact
512-byte record, independently decodes each header and timing precision, and
freezes the complete owner-to-segment table before the first decoded amplitude
array becomes available. Whole-object/coalesced trace start time is never used
as the identity of a later record sample.

A fail-closed implementation check also found that the original EXP-0010
machine registration mistyped its claimed-unchanged response-grid
cardinalities as `20001/5001`. Before implementation completed or any private
EXP-0010 access occurred, ADR-0049 added correction 1, SHA-256
`e034cd936c1022fb1f466578e8733c9af9cc28cd3e686f0fad30a5c97d8c82d7`.
The original registration remains immutable and is still required; the
correction restores only the frozen EXP-0008/0009 `16385/4097` grids. No
threshold, production science, corpus, slice, reference identity, or claim
boundary changed.

The actual Rust generator and actual Python evaluator passed one project-
authored public cross-language fixture with:

* two stations, two intervals, three components per station, different station
  and interval phases, twelve nonzero warm-up suffixes, and twelve left/right
  boundary-overlap objects;
* 24 independently hashed records, 12 precision-bounded uninterrupted
  segments, 12 internal transport-record boundaries, and zero signal-state
  resets at those boundaries;
* all 60 expected exact raw-record/source-index owners mapped once, including
  the registered positive 93,000 ns fixed-header-to-Blockette-1001 boundary;
* exact Rust production, expected-owner, object-manifest, and Python aggregate
  JSON with deterministic regeneration; and
* public result deterministic summary SHA-256
  `8014b27a6598a9bcfb285e3550d730ae4a21c9058a60b847a6b1920c21c20325`.

The 11 focused Python tests cover deterministic Rust regeneration; exact owner
rows; station/input permutation invariance; amplitude mutation with an
unchanged value-free plan hash; header-only/full-decode disagreement; one
processing invocation per uninterrupted two-record segment; gap and overlap
splits; duplicate identity refusal; wrong owner, source index, record hash,
header, and sample rate; malformed records; atomic no-clobber behavior; and the
public JSON artifact cap. The Rust `gate_a_coverage` example has 23 passing
tests and retains separate `/7`, `/8`, and `/9` schemas, exporter identities,
and deterministic hash domains.

The complete local `cargo xtask ci` gate passed after these changes:
1,400/1,400 Rust tests, doctests, all-feature rustdoc, workspace/fuzz strict
Clippy, dependency policy, EarthScope libmseed differential verification,
28,107 deterministic fuzz-smoke cases, repository lints, and all 205 Python
tests with Ruff and strict mypy. The completion-status audit returned its
expected checkpoint exit with 20 implemented, 26 partial, 50 unimplemented,
zero externally blocked, and zero invalid/stale required rows.

This is registered project-authored synthetic/fault-injection and component
evidence only. No provider payload, private waveform, prior sealed export,
reference value, plot, protected outcome, or detector result was opened. It
does not establish a scientific Gate-A result, detector performance, latency,
warning capability, or operational qualification. At that implementation
milestone, private scientific access still required the public merge and a
separate exact internal source/lock/package/schema/command binding.

### 3.8 ADR-0050 public natural-signal contract audit

EXP-0010 subsequently completed under its exact merged binding and closed at
the registered `fail_stage_two_numerical_threshold`: every raw-record/source-
sample target mapped, state topology and all six response grids passed, and
best lag was zero, but all fourteen natural channel/axis/station slices missed
the frozen normalized-RMSE and zero-lag-Pearson criteria. ADR-0050 prohibits a
same-lineage retry, threshold revision, or causal attribution from those
private values.

The follow-up audit uses only public code and project-authored fixtures. It
independently reconstructs all three registered bounded-full root families,
the fourth-order 0.5-20 Hz target, selected residual FIR, causal 65-tap
100-to-50 Hz decimator, transport-boundary state, gap/overlap reset, 30-second
post-reset validity edge, and oblique orientation. Rust binds the same fixture
to its actual cascade, selected FIR, resampling coefficients, reset behavior,
validity constants, and orientation transform. The fixture contains impulse,
sinusoidal transition/passband, and deterministic broadband signals. Chunked
versus one-shot SciPy state differs by at most `3.56e-14`; the independent
orientation reconstruction residual is `7.11e-15`.

For every `0/4`, `2/4`, and `4/6` family, passband controls have normalized
RMSE below `0.00038`. A project-authored 0.3 Hz plus 4 Hz transition signal has
normalized RMSE `0.13491-0.13493`, zero-lag Pearson about `0.99115`, and peak
ratio about `1.1295` when the finalized reference applies its registered
permanent 0.25/0.4/22/25 Hz spectral taper. The no-extra-prefilter controls pass
with normalized RMSE below `0.00035`; isolating time-domain zero-mean/tapering
alone also passes. The extra reference spectral taper therefore creates a
specific value-independent contract divergence: it removes 0.25-0.4 Hz energy
that production's causal Butterworth target attenuates but retains.

The committed machine artifact is
`tests/fixtures/gate-a-contract-audit/v1/reference.json`, 178,659 bytes, file
SHA-256 `4e6555f8d2b819baeffbe7db1cab1d425b6b3465d94ebb9575c5ebc18a830a7c`,
with deterministic summary SHA-256
`a8ae3bd3b6bd45189f29c4765bbc3ef981db34d506a2cd9f48edba45cebcf261`.
Its five focused Python tests and Rust cross-language test are registered
project-authored synthetic/fault-injection evidence. The audit does not prove
that production or the finalized reference is physically authoritative, does
not attribute any private EXP-0010 value to this counterexample, does not alter
the frozen natural thresholds, and is not a Gate-A/C1 pass, detector result,
latency result, warning claim, or operational qualification.

The complete local aggregate gate passed with 1,401/1,401 Rust tests, 210/210
locked Python tests, strict Rust/Python lint and type checks, doctests, all-
feature rustdoc, dependency policy, the EarthScope libmseed differential,
bundled-context verification, 28,107 deterministic fuzz-smoke cases, and
repository/workflow/TOML checks. This is one Windows maintainer environment;
hosted and independent-platform execution remain separate evidence.

### 3.9 EXP-0011 bounded-target public contract

ADR-0051 and EXP-0011 retain the terminal EXP-0010 result and every production,
corpus, raw-record/source-sample, segment-topology, response-grid, natural-limit,
edge, review, resource, and claim boundary. The sole registered change is a new
finalized offline reference identity,
`evalresp-composed-bounded-target/1`. It evaluates the complete ObsPy response
and the independently designed fourth-order 0.5-20 Hz Butterworth target on the
same first-even default SciPy next-fast grid at or above twice the native
segment length. It constructs one exact NumPy `rfftfreq` array and passes that
unchanged to ObsPy's `get_evalresp_response_for_frequencies` and the independent
target. It composes the target and declared delay directly with the response
denominator, makes no separate inverse, and refuses a wrong response shape,
zero/non-finite non-DC response bins, or a non-finite transfer. DC is zero; the
required Nyquist bin must meet the registered relative reality tolerance before
being made exactly real. The transformed segment then enters the unchanged
causal 65-tap Hamming anti-alias stage.

The initial public v1 identity used the default next-fast result directly. A
project-authored 257-sample counterexample exposes a cross-library contradiction
without provider data: `next_fast_len(514)` is odd 525, ObsPy's evalresp helper
ends its grid at 50 Hz, and NumPy's odd RFFT ends at
49.904761904761905 Hz. The exact grids therefore differ. The additive
correction retains the response, target, delay, thresholds, and every other
boundary while selecting the first even default next-fast length (528 in that
case).

The first even-grid attempt still refused before metrics because exact topology
does not guarantee byte-identical floating arrays from separate constructors.
ObsPy 1.5.0 uses `linspace`; NumPy 2.5.2 uses `rfftfreq`. A public exhaustive
scan of native lengths 1–100,000 reached 1,197 distinct even next-fast lengths;
344 arrays differed by floating rounding. The first counterexample is native
length 7 and `nfft=14`, where six bins differ and the first values are
`7.142857142857143` versus `7.142857142857142 Hz`; the maximum difference is
`7.105427357601002e-15 Hz`. Correction 2 passes the one exact NumPy array
directly to evalresp and the target, with no tolerance, interpolation, or
relabeling. Tests cover the full public scan and actual ObsPy evalresp for every
root family at native lengths 7, 11, 257, and 2,003.

The public audit uses only project-authored impulse, step, passband multitone,
low-transition, high-transition, and deterministic broadband signals for the
registered `0/4`, `2/4`, and `4/6` root families. All 18 combined-target
comparisons pass the frozen natural limits, with normalized RMSE from
`0.00029768` through `0.00048906` and best lag zero. The old permanent-prefilter
low-transition controls remain failed at normalized RMSE `0.13491-0.13493`.
Deliberate 10% response-gain and target-gain mutations fail every family/signal
comparison. Separate focused tests exercise ObsPy 1.5.0 evalresp for every root
family, exact grid/DC/Nyquist handling, finite and no-clobber failures, and the
unchanged record-aware processor seam.

The immutable pre-correction artifact remains
`tests/fixtures/gate-a-bounded-target-reference/v1/reference.json`, 39,823 bytes,
file SHA-256
`b6567b0d0c7e0e230ce758cee7b6c1feb7cb0b2ea982862eb5f49020d125ba10`,
with deterministic summary SHA-256
`cc827b8b383203f3142d63d206a66f1aded3fbfffb3dc7e3c5a6d3b588d3757c`.
The even-grid artifact remains
`tests/fixtures/gate-a-bounded-target-reference/v2/reference.json`, 40,604 bytes,
file SHA-256
`e2922ebb8d6a9295ef1fcdc24c309a94429570a23f86ea88703d6980d540e5f6`,
with deterministic summary SHA-256
`5a6770b428c3f55bd4af8eadc48fb8a2cae28f4bafa37120af4ec016718de30d`.
The exact-frequency current artifact is
`tests/fixtures/gate-a-bounded-target-reference/v3/reference.json`, 41,567 bytes,
file SHA-256
`13c24835e8e86c710c91a1ef4f65c2eac59297970cde57baaa4ec0a4aadcffce`,
with deterministic summary SHA-256
`6229643d8451584224b312d1bba8ac89ee03446fc743b1e65d5411c8a720fbd8`.
Rust checks that its shared production-output hashes are identical to the
ADR-0050 cross-language source vectors; the existing Rust-generated EXP-0010
fixture remains the record/sample and segment-topology gate. No provider value,
sealed artifact content, private segment length, or protected outcome was used
in the public correction or audit. This is registered project-authored
synthetic/fault-injection evidence, not the pending EXP-0011 natural-record
verdict, physical authority, detector selection, latency, warning, or
operational qualification.

The complete local public gate passed with 1,402/1,402 Rust tests, 241/241
locked Python tests, Rust/Python formatting and strict lint/type checks,
doctests, all-feature rustdoc, dependency policy, the 22-case EarthScope
libmseed differential, bundled-context verification, 28,107 deterministic
fuzz-smoke cases, and repository/workflow/TOML checks. The completion audit
returned its required nonzero continuation status with exactly 20 implemented,
26 partial, 50 not-implemented, zero externally blocked, and zero stale rows.
These are local Windows maintainer results; hosted and independent-platform
execution remain separate evidence.

### 3.10 EXP-0012 native sensitivity/passband public harness

The EXP-0012 harness is public-only implementation evidence created before any
new private waveform access. The value-free planner freezes exact record,
segment, source-sample, timing-precision, and candidate-count topology from
bounded headers. Production schema 2 replaces repeated per-sample owner objects
with exact contiguous owner and comparison runs, retains zero-valid warmup and
reset frames, and continues to omit raw provider values. The independent
evaluator expands and verifies every run, decodes the same records with ObsPy,
uses the exact StationXML sensitivity, and applies SciPy's registered
second-order 0.5 Hz high-pass followed by second-order 20 Hz low-pass at native
100 Hz with 150-sample warmup and zero lookahead.

Project-authored tests cover registration and production mutation refusal,
compact run ordering and coverage, value-free row hashing, exact warmup and
interval boundaries, pass/fail/insufficient numerical outcomes, both required
instrument classes, lowest/highest reference-only RMS selection, all three
catalog contexts, every reset/recovery selection, candidate-name-blinded plot
metadata, no-clobber behavior, artifact-budget refusal, and atomic diagnostic
cleanup. The accepted EXP-0012 registration and inherited three-context review
criteria validate against the implemented schemas without reading provider
waveform values.

Review artifacts and every derived value remain private outside Git. The
implementation supplies registered synthetic/fault-injection and component
evidence only. It does not establish a natural-record result, full response
removal, broadband physical accuracy, detector or picker performance, latency,
warning capability, protected comparison, or operational qualification.

## 4. Known limitations and what was not verified

* **The viewer was not executed in a browser during this validation.** The
  available preview surface renders local files as static snapshots without
  running scripts, so only the structural checks above were performed. Its
  runtime behavior is unverified.
* **The velocity model is a constant-velocity placeholder.** It pins units,
  ordering, and uncertainty plumbing. It is not a regional structure model, and
  its fractional-uncertainty band is a declared convention, not a measured
  distribution.
* **The attenuation relation is project-authored and synthetic.** No
  coefficient in it was fitted to any data.
* **The Gaussian observation update is a transparent baseline**, not a
  calibrated fusion. It uses an exponential spatial covariance with an assumed
  correlation length and assumed observation uncertainty.
* **The direct nowcast is PLUM-inspired only.** It is not JMA PLUM and is not
  validated against that method.
* **`bounded_reorder` is a stream-stage operation.** It reorders packets in the
  emitted sequence and records the move, but it does not model a receiver's
  reassembly window.
* **The fault model uses a spherical Earth and local plane offsets.** A
  production regional model may need more exact geodesy and 1-D or 3-D travel
  times, while keeping the same contract.
* **The rupture model has no onset uncertainty**, so it never emits the
  `uncertain` patch state the production contract also supports.
* **No real provider data was opened by this public implementation
  validation.** The hash-bound Stage-2 command is designed to read retained
  private objects outside Git after separate authorization; nothing in the
  synthetic result establishes real waveform accuracy, detector behavior, or
  warning capability.

## Public audit fixture conformance across platforms

The ADR-0050 and EXP-0011 public synthetic artifacts remain immutable and
retain their original file and summary hashes. EXP-0011 binds that exact
committed predecessor file, rather than hashing a newly calculated artifact
whose floating-point bytes can differ between platform math libraries.
Reads remain bounded and refuse a changed source hash.

Tests keep exact same-runtime repeatability, frozen-file integrity, configuration,
registration, metadata and categorical verdicts. Cross-platform calculations
use the existing Rust coefficient, whole-vector, geometry and state boundaries;
other derived values use the existing 5e-9 + 5e-12 * abs(reference) fixture
convention. Calculated sample-bit digests describe the actual local values and
the generated summary digest is verified. The byte-exact CLI check remains
distinct from numerical conformance. No fixture is regenerated in place and
no registered natural/protected scientific criterion or production DSP changes.
