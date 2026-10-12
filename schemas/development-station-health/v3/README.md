# Development station input, motion and direct-field health /3

`StationState` carries `eew.product.development-station-health/3` only when the
explicit live direct nowcast consumer is enabled. The
[shared typed reader](../../../crates/eew-backend/src/live_station/view.rs)
retains [/1](../v1/README.md) input/clock/loss fields and [/2](../v2/README.md)
motion counters. It requires both `motion` and `nowcast`; /1–2 omit `nowcast`.

`nowcast` records the derived configuration SHA-256, original literal config
SHA-256, existing `NowcastConfig`, window and expiry counts, supported PGA/PGV
cell counts and cumulative cell/input comparisons. These counters establish
processing/support, not scientific accuracy, independent exposure or latency.

Native [/2 direct fields](../../direct-motion-nowcast/v2/README.md) share the
ordered `products.json` history with motion and detector products. The bound is
1,000 envelopes / 15 MiB with original-body withdrawal capacity reserved for
active motion and direct fields. Configuration authority and immutable prefixes
are checked before the unseen suffix is admitted. Host/source clocks, sample age,
uncertainty and spatial applicability remain unqualified; warnings remain disabled.
