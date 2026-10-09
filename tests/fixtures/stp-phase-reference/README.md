# Authored STP phase conformance fixtures

These invented events/stations contain no provider payloads. Current/legacy
headers, original blank lines, CRLF, blank locations, detailed phases, signed
offsets and exact nanosecond rollover exercise the Rust ingestion reader.
expected.json was produced by primary_development_join.parse_phase in the
independent Python reference on these exact bytes. Provider quality is retained,
not calibrated, and phase arrival is the phase-header origin plus its offset.
