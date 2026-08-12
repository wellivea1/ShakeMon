# Parser fuzzing follow-up

Tracking item: **SEC-001 — add continuous fuzzing before untrusted transport input**.

Format 1 introduces a length-delimited binary envelope and JSON manifest reader.
For this synthetic milestone, property tests exercise arbitrary non-empty payload
round trips, bounded lengths, version rejection, byte corruption, JSON corruption,
hash mismatch, and malformed/truncated input paths. Ordinary tests never accept
network or provider input. This is sufficient component evidence for the current
trusted synthetic fixture, not for an adversarial live feed.

Before any untrusted provider adapter or externally supplied capture is accepted,
SEC-001 requires:

1. cargo-fuzz targets for `decode_envelope` and manifest verification;
2. seed corpora containing every supported and malformed length/version boundary;
3. sanitizer runs on Linux and at least one independent Windows parser run;
4. crash and timeout corpus retention with provenance;
5. CI or scheduled execution with a documented budget and triage owner;
6. an ADR if fuzz evidence changes the format or unsafe-code policy.

The promotion trigger is the first proposal to consume capture bytes not produced
by the trusted local writer. Until SEC-001 closes, such input is out of scope.
