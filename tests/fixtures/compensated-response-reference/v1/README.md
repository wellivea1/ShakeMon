# Compensated response reference

This fixture uses the existing project-authored 0/4, 2/4 and 4/6 response
families from the Gate A contract audit. It contains no provider data or waveform
fit. The earlier frozen fixture supplies the candidate tap counts and ridge
exponents. SciPy solves the same real ridge problem through augmented QR and
independently checks it through augmented SVD, avoiding normal-equation
accumulation in the reference. The absolute coefficient criterion remains 1e-8.

Run `generate.py` with the pinned eew-reference environment (Python 3.14,
NumPy 2.5.2, SciPy 1.18.0, ObsPy 1.5.0). It prints JSON to standard output;
capture into a new file and compare with `reference.json`. Preserve the frozen
fixture. The Rust v5 reference test checks every coefficient, tap count and ridge
exponent; separate streaming and natural development checks cover application.
