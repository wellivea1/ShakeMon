# Contributing

Contributions must advance one bounded milestone in the current iteration or one
of the standing capture, evidence, security, or documentation lanes. Read
[`AGENTS.md`](AGENTS.md) first.

## Change expectations

1. State the current iteration, bounded result, evidence class, and affected gate
   or risk.
2. Follow accepted ADRs. Record contradictory evidence in a new ADR instead of
   silently redesigning the system.
3. Keep production scientific work in Rust and research-only Python outside the
   live critical path.
4. Add the smallest appropriate unit, property, integration, conformance, and
   failure-mode tests.
5. Preserve compatibility readers for every released capture or schema version.
6. Update provenance, security, provider-rights, and patent/FTO records when a
   boundary changes.
7. Run `cargo xtask ci` and report any gate that was not actually run.
8. Update [`docs/STATUS.md`](docs/STATUS.md) with exact evidence and one next
   bounded action.

Do not commit credentials, `.env` files, local capture objects, restricted or
provider-derived waveform data, logs containing payloads, or machine-specific
paths. Do not add a license header until the Iteration 0 licensing ADR is accepted.

## Claims

A passing test or polished demo is component evidence. It must not be described as
better earthquake accuracy, warning time, reliability, calibration, or public
qualification. Use `pass`, `fail`, or `insufficient evidence` under
[`docs/02-evaluation-goals.md`](docs/02-evaluation-goals.md).

## Review checklist

- Crate and module boundaries remain non-speculative.
- Every queue has capacity, overflow, and shutdown behavior.
- UTC and monotonic values cannot be mixed.
- Configuration rejects unknown fields and repository-local capture storage.
- Errors reach the application boundary and cause correct exit status.
- No raw payload is logged.
- Immutable data are never rewritten in place.
- Documentation links and the generated-plan freshness check pass.
- No scientific or warning capability is implied.
