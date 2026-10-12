# Live direct observed-motion nowcast /2

`GroundMotionGrid` carries `eew.product.direct-motion-nowcast/2` only for the
explicit finite development live-shadow consumer. The
[typed reader](../../../crates/eew-products/src/direct_motion.rs) retains the
historical /1 operator, native inputs, configuration, support, missing values and
unknown uncertainty. Historical /1 omits `live_timing`; /2 requires it.

`live_timing` records separate evaluation and completion UTC/monotonic readings,
the monotonic expiry, declared clock basis and `data_age_qualified: false`.
Cells and oldest contributor age use evaluation UTC. Availability uses actual
completion UTC; presentation expiry adds the remaining same-process monotonic
lease to completion UTC. UTC/source accuracy and delivery remain unqualified.
No captured or prospective latency evidence is implied.

The existing operator takes the maximum larger-horizontal component peak after
the authored power-distance decay, bounded by the configured radius. It is not a
calibrated spatial model, posterior, physical upper bound or qualified JMA PLUM
implementation. Eligible duplicate instruments at one site are withheld. Missing,
stale and unavailable inputs remain distinct from zero. Sigma remains unknown;
MMI and warning capability are disabled on this live path.

Original station /2 bodies, revisions, full payload hashes and original leases
are bound by [backend preflight](../../../crates/eew-backend/src/service/live_station.rs).
An active body revision equals its envelope revision. An expired envelope retains
the original body and increments the envelope revision by one. Expiry, loss,
failure and finite completion withdraw; a later episode uses a new product ID.
The backend adopts unseen native suffixes atomically and preserves reconnect.

The console uses accepted publication monotonic time plus local elapsed time to
withhold a field at its display deadline. Missing timing or a non-compatible
connection also withholds it. This does not change the native body or lifecycle
and does not qualify inter-process delivery accuracy. Replay clocks do not age
live fields. Saved-site fusion and policy retain their historical /1 contracts;
this live path currently serves map and original-product inspection.
