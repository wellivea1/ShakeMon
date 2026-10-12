# Live development source revision /3

`eew.product.source-revision/3` extends the existing unknown-coverage /2 source
reader for explicit finite development live shadow. The
[typed reader](../../../crates/eew-products/src/source_v2.rs) preserves /2 and
requires `live_timing` only for /3. Known source /1 readers also remain unchanged.

The source consumes original unselected station candidates and refined picks,
their full native-envelope hashes and admitted StationXML receiver epochs. P and
S assessments remain unchanged. Indeterminate assessments are excluded by default;
an explicit existing `SystemSourceConfig.indeterminate_phase: assume_p` retains
the original assessment and assumption. Provider event/header geometry and
catalog answers do not enter the fitter. At least four distinct stations remain
required. The same bounded deterministic Rust fitter, event lifecycle and
conditional arrival arithmetic serve historical and live consumers.

`live_timing` records session-start UTC, fit-start and fit-completion UTC/monotonic
readings, publication UTC/monotonic readings, monotonic expiry, clock basis and
`data_age_qualified: false`. `fitting_performed` distinguishes a numerical update
from retained-fit lifecycle bookkeeping. Source generated/effective seconds are
relative to the declared session UTC; expiry seconds are a presentation of the
remaining monotonic lease. Native input availability is checked against original
same-process monotonic processing times; a backwards UTC jump does not prevent
expiry admission. Host/source UTC and inter-process delivery accuracy
remain unqualified. Metadata-admission provenance retains its original normalized
record identity and separate actual registration clock.

Observation retention uses original pick-processing monotonic time, with a
conditional host/source UTC age refusal. The earliest assigned input lease bounds
source products alongside their event lease. Idle polling does not revise fits.
Known loss, failure, expiry and finite completion withdraw products; source and
alert state remain separate. A capture failure can withdraw original bodies
without the scientific worker lock. Such an expired native envelope increments
its revision while retaining the previous body; ordinary lifecycle products carry
their updated source body. Unadmitted bookkeeping is retired before recovery.

Origin/location uncertainty remains absent, probability is not invented and
live magnitude is unavailable. Fixed depth and constant velocities are authored
development assumptions. Tentative/boundary or poor-coverage geometry emits no
new arrival fields. Existing arrival /1 and hypothesis /1 payloads retain their
scientific values and add live timing/provenance. Arrival sensitivity surfaces
exclude source/clock error and supply no qualified countdown.

The existing `SystemSourceConfig` file is at most 65,536 bytes and is retained
literally before provider contact. The consumer bounds metadata epochs, original
candidates/picks, observations, updates, evaluations and native history. A 500 ms
admission/fit/publication budget uses cooperative grid/refinement refusal and
rejects the complete output cut. It is a refusal limit, not a performance claim.
Saved sites now consume separate [nominal P/S references](../../nominal-site-arrivals/v1/README.md)
with original parent identities and explicit replay/live clocks. Live magnitude,
prediction/intensity children, motion-site and policy clock contracts remain
separate work. Warnings and protective action remain disabled.
