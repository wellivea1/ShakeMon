# Python research boundary

No Python scientific package is created in this milestone.

Future Python code may support research, training, calibration, offline replay,
reference comparisons, or non-authoritative reporting. It is not part of the live
alert critical path and may only emit versioned artifacts through an explicit,
tested production boundary.

When research code is introduced, it requires a uv-managed locked environment,
Ruff formatting and linting, strict mypy for maintained modules, pytest, data and
model provenance, deterministic seeds or registered stochastic behavior, and
clear separation from authoritative Rust execution.

The small Python files currently under `tools/` validate repository documents;
they contain no seismological or real-time logic.
