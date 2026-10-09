# Bundled demo reference

`windows-msvc.json` is the exact synthetic demo trace exported at source commit
`d50407306189f1db15bf7ffdf1d2d7c87a3708dd` with Rust 1.97.0 on Windows x86_64 MSVC.
It contains four serialized journal entries and three snapshot variants, retaining
the bytes used by the four original fingerprints. Its SHA-256 is
`003497a4958630e5de3c8a57fe41dc65c67ada0f0d45492e6904a9cb8effd30d`.
The hosted Windows trace at `e335177229dbc0da25ccb2a94d0a3237715a668e` is identical.

The backend determinism test preserves those pins and exact same-runtime hashes.
All platforms also compare the complete trace: structure, ordering, identities,
units, clocks, revisions, categorical decisions and nonderived values are exact.
Only named calculated fields use the existing product reference-vector absolute
bound of `2e-9`; the bound was not fitted to the native traces. The support module
owns the field list and refusal regressions. Production calculations are unchanged.

This authored fixture has no provider records. It is synthetic component evidence;
it does not qualify scientific decisions, accuracy or warning latency.
