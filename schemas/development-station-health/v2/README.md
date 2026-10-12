# Development station input and motion health /2

`StationState` carries `eew.product.development-station-health/2` only when the
explicit finite live-shadow station motion consumer is enabled. The
[shared typed reader](../../../crates/eew-backend/src/live_station/view.rs)
retains the [original /1](../v1/README.md) channel, clock, loss and processing
fields and adds a required `motion` object: configuration SHA-256, observed
windows, supported PGA/PGV windows, expiry products and conversion resets.
The /1 payload must omit this object; mixed versions are refused.

The health product is distinct from native `StationGroundMotion` products using
`eew.product.station-observation/2`. The existing independent causal observer
consumes the same admitted /5 frames as the station detector. Native and fixed-FIR
converted peaks retain original inputs, metadata, coefficients, support and
conversion delays. Unknown uncertainty and source-clock accuracy remain explicit.

The process-local view and existing private `products.json` array retain ordered
native revisions, capped at 512 envelopes / 15 MiB. Admission reserves one slot
and original-body bytes for each active motion withdrawal. Backend preflight
validates the motion configuration and native typed bodies before adopting a cut;
coalescing applies only the unseen suffix. Reconnect exposes the latest revision
of each product through the existing snapshot and signed local message protocol.

Actual same-process clocks bracket motion computation. Its 30-second lease uses
monotonic time; wall-clock changes cannot extend that lease. Known input loss,
capture failure, lease expiry and finite-capture completion append an expired
revision with the original measurement body. A subsequent episode receives a new
identity. Capture-failure withdrawal does not acquire the scientific worker lock.

Host UTC, natural three-component live coverage and latency remain unqualified.
This consumer creates no source, spatial motion grid, intensity or warning
authority. Existing raw-capture, /1 health and native motion readers are preserved.
