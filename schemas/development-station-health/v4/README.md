# Live development health: source processing (v4)

[Contract index](../../../guide/reference/README.md) ·
[Live-development guide](../../../guide/live-development.md)

Use this payload to inspect the finite live source consumer's configuration,
input support, work and publication state. Health counters describe the run;
they do not establish source accuracy or qualified delivery latency.

`eew.product.development-station-health/4` is used only when the explicit finite
live source consumer is enabled. The
[typed reader](../../../crates/eew-backend/src/live_station/view.rs) preserves
[/1](../v1/README.md), [/2](../v2/README.md) and [/3](../v3/README.md). /4 requires
`source`; independent motion and direct nowcast remain optional and retain their
own summaries. /1–3 omit `source`. Direct nowcast still requires motion.

`source` binds literal and derived configuration SHA-256 values and the existing
`SystemSourceConfig`. It records original phase assessment/assumption counts,
admission/refusal/retention counters, updates/evaluations, births/revisions,
registered metadata epochs, active hypotheses and publication/withdrawal counts.
Counters establish development processing and support, not independent exposure,
calibrated source accuracy or latency. Host/source clocks remain unqualified.

The same ordered native history retains station, source, hypothesis and arrival
products, with reserved original-body withdrawal capacity and a 15 MiB byte bound.
Source mode permits at most 2,000 native envelopes. Backend preflight checks
immutable prefixes, configuration authority, original pick/candidate bodies and
hashes, phase assumptions, source clocks and arrival values before adoption.
Signed reconnect preserves the latest native revision. The console withholds
disconnected or display-expired live products without changing scientific bodies.

See the [live source contract](../../source-revision/v3/README.md) for evidence
limits and clock semantics. These products do not enable warnings, protective
action or operational qualification.
