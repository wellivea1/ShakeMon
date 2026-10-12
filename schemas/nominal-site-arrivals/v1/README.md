# Conditional nominal-site P/S references /1

`eew.product.nominal-site-arrivals/1` is a backend-produced inspection reference
at a saved nominal surface coordinate. It is separate from nominal-site motion,
the original source/arrival fields, policy, qualified site impact and alerts.
The [typed reader](../../../crates/eew-products/src/site_arrival.rs) and
[producer](../../../crates/eew-backend/src/site/arrival.rs) preserve those owners.

Each source track identifies the original source and P/S native envelopes by ID,
revision, schema and SHA-256 of `serde_json::to_vec(ProductEnvelope)`. This is the
original producer envelope representation, not protocol canonical content. The
source's consumed configuration hash and velocity model identity remain visible.
The original declared grid/distance scope, tentative geometry, missing arrivals
and invalid binding produce explicit absence. Tracks remain separate; no fusion
or interpolation occurs.

The shared point-source operator evaluates P/S fast, nominal and slow sensitivity
at the actual saved nominal coordinate, with receiver depth zero. Values are
seconds relative to the original source session UTC start. The sensitivity values
exclude source origin/location error, source/host clock error, coordinate radius,
elevation and site response. They are not calibrated coverage or a countdown.
Unknown uncertainty is never replaced by zero. The existing value-free
site-impact statement remains unchanged.

The clock is explicitly tagged `replay` or `live`. Replay retains its evaluated
position and data UTC. Live records actual evaluation/publication UTC and
same-process monotonic readings, an expiry bounded by all original source/arrival
leases, and unqualified data age/delivery accuracy. Backwards UTC cannot extend a
monotonic lease. Parent or site changes revise; clock advancement alone does not.
Expired, missing, disconnected or mismatched parents withhold values. The client
does not modify original native bodies or infer a live age from replay time.

There is one bounded product per site, at most 64 source tracks, and explicit
capacity/message-budget refusal. Private deletion removes the site's references
and coordinate history through a fresh transport epoch while preserving original
live native scientific products. No new provider contact, model selection,
warning delivery or protective action follows from this format.
