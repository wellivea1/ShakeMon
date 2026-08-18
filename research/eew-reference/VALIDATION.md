# Validation and limitations

_Last updated: 2026-08-18._

This document records what was actually executed, what it established, and what
remains unverified. A check is listed as passing only if it ran.

## 1. Environment

| Item | Value |
| --- | --- |
| Platform | `x86_64-pc-windows-msvc` |
| Python | 3.14.5 (floor declared as 3.12) |
| NumPy | 2.5.2 |
| Resolver | `uv` 0.11.17, `uv.lock` committed |

The declared floor is 3.12 rather than 3.11 because the NumPy 2.5 type stubs use
`type` statements that `mypy` only accepts from 3.12. Claiming 3.11 would assert
support that was not, and could not be, type-checked here.

## 2. Gates executed

| Gate | Result |
| --- | --- |
| `uv sync --locked` | pass |
| `uv run ruff format --check .` | pass, 18 files |
| `uv run ruff check .` | pass |
| `uv run mypy --strict src/eew_reference` | pass, 14 source files |
| `uv run mypy --strict src/eew_reference tests` | pass, 18 files |
| `uv run pytest` | pass, 135 tests |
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
* **No real provider data is involved anywhere in this package**, by design.
  Nothing here establishes anything about real waveform admission, real metadata
  epochs, or real detector behavior.
