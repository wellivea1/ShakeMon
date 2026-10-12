# Post-session station-motion review /1

`eew.product.post-event-station-motion/1` is an experimental review payload in
the existing `station_ground_motion` envelope kind. Its distinct product ID is
introduced at revision 1 with lifecycle `final`, no expiry and no warning
capability. Original causal motion products, policy history and alert records
retain their identities, times and content. A final review cannot be revised
through the existing product store.

Enable `post_event_review_development: true` inside the historical descriptor's
existing `station_motion_development` configuration. The default is false. This
downstream toggle does not change the original scientific processing identity.
The session product reports review availability or the reason it is withheld,
including the latest `review_available_unix_nanos` when available.
A truncated or unavailable scientific run produces no prefix review.

The producer summarizes all original `upsert` station-motion windows for each
stable instrument product. Expiry revisions do not count as measurements. It
selects the maximum larger-horizontal amplitude separately for PGA (`m/s^2`) and
PGV (`m/s`), retaining the complete winning original JSON payload, including
opaque trace/extension fields, its product ID,
revision, original created/effective times and SHA-256 of compact JSON payload
bytes. Equal values retain the first submitted window. Observed zero remains
zero; missing or clipped inputs cannot supply a peak. Unknown clipping remains
explicit. Counts retain submitted windows, unavailable measurements, clipping
states and conversion resets; they do not count independent observations.

The input manifest hashes every original contributing envelope in schedule order:
for each envelope, append the eight-byte little-endian unsigned length of its
compact `serde_json` bytes, then those bytes. The review producer's configuration
hash binds the interpreted historical descriptor, including its original file
references and input hashes. Original motion payloads keep their existing
configuration identities. These engineering hashes do not authenticate an
operator or establish statistical independence.

Availability is at least the exclusive raw-session end and the latest original
window's modeled availability. The backend extends modeled playback when needed
to reach this processing boundary; raw waveform viewport bounds remain the
original session interval. The console uses that readiness within its existing
one-hour drawable playback limit. Seeking backward creates a coherent stream without
future reviews. Seeking forward and reconnecting recover the same final products.
Existing signed messages and explicit private replay reconstruction carry the
new envelopes through their existing readers.

The client validates the final lifecycle, identity, review-only status, clocks,
support counts and selected original payload hashes before showing a separate
post-session station inspection section. Review payloads do not enter current
causal station lists, motion maps, nominal-site motion or policy evaluation.

This is a final review of retained causal 0.5–20 Hz windows. It is not an acausal
finalized DSP result, a full-band event maximum, JMA instrumental intensity, an
interpolated spatial field, damage assessment or agency observation. Whole-run
unavailable windows, refused and unnormalized records remain explicit. Original
sample times, clock accuracy, instrument quality, calibration and unknown total
uncertainty remain as declared by the original observations. Later review values
cannot establish what was available to an earlier decision or qualify warning
latency. External warning delivery and protective action remain disabled.
